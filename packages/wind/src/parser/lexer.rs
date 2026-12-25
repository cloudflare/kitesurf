// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Byte/UTF-8 ES2025 lexer with SWAR ASCII fast paths and context re-lexing.

mod ident;
mod literals;
mod strings;
mod swar;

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
pub(crate) use strings::{decode_string, decode_template_quasi};
pub(crate) use swar::{swar_prescan_skip, swar_string_stop_len};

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

const fn punct_lut() -> [Option<(Punct, bool)>; 256] {
    let mut table = [None; 256];
    table[b'{' as usize] = Some((Punct::LBrace, false));
    table[b'}' as usize] = Some((Punct::RBrace, false));
    table[b'(' as usize] = Some((Punct::LParen, false));
    table[b')' as usize] = Some((Punct::RParen, false));
    table[b'[' as usize] = Some((Punct::LBracket, false));
    table[b']' as usize] = Some((Punct::RBracket, false));
    table[b';' as usize] = Some((Punct::Semicolon, false));
    table[b',' as usize] = Some((Punct::Comma, false));
    table[b':' as usize] = Some((Punct::Colon, false));
    table[b'~' as usize] = Some((Punct::Tilde, false));
    table[b'.' as usize] = Some((Punct::Dot, true));
    table[b'=' as usize] = Some((Punct::Assign, true));
    table[b'+' as usize] = Some((Punct::Plus, true));
    table[b'-' as usize] = Some((Punct::Minus, true));
    table[b'*' as usize] = Some((Punct::Star, true));
    table[b'/' as usize] = Some((Punct::Slash, true));
    table[b'%' as usize] = Some((Punct::Percent, true));
    table[b'!' as usize] = Some((Punct::Not, true));
    table[b'<' as usize] = Some((Punct::Lt, true));
    table[b'>' as usize] = Some((Punct::Gt, true));
    table[b'&' as usize] = Some((Punct::BitAnd, true));
    table[b'|' as usize] = Some((Punct::BitOr, true));
    table[b'^' as usize] = Some((Punct::BitXor, true));
    table[b'?' as usize] = Some((Punct::Question, true));
    table
}

static PUNCT_START: [Option<(Punct, bool)>; 256] = punct_lut();

/// Token kinds produced by the lexer.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum TokenKind {
    Eof,
    Ident { has_escape: bool },
    PrivateIdent { has_escape: bool },
    Keyword(Kw),
    Number { legacy_octal: bool },
    BigInt,
    String,
    TemplateNoSub,
    TemplateHead,
    TemplateMiddle,
    TemplateTail,
    RegExp,
    Punct(Punct),
}

/// Token with source span and automatic-semicolon-insertion flag.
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

const fn ident_cont_lut() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        table[i] = if b.is_ascii_alphanumeric() || b == b'_' || b == b'$' {
            1
        } else if b == b'\\' || b >= 0x80 {
            2
        } else {
            0
        };
        i += 1;
    }
    table
}

static IDENT_CONT: [u8; 256] = ident_cont_lut();

/// Zero-copy byte lexer over a UTF-8 source buffer.
pub struct Lexer<'a> {
    pub(crate) source: &'a str,
    pub(crate) bytes: &'a [u8],
    pub(crate) pos: u32,
    pub(crate) number_value: f64,
    trivia_line_term: bool,
    forbid_html_comments: bool,
}

impl<'a> Lexer<'a> {
    /// Creates a lexer positioned at the start of `source`.
    pub fn new(source: &'a str) -> Self {
        Self {
            source,
            bytes: source.as_bytes(),
            pos: 0,
            number_value: 0.0,
            trivia_line_term: false,
            forbid_html_comments: false,
        }
    }

    /// Creates a module lexer: Annex B HTML-like comments are SyntaxErrors, not comments.
    pub fn new_module(source: &'a str) -> Self {
        Self {
            forbid_html_comments: true,
            ..Self::new(source)
        }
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

    #[inline(always)]
    fn scan_ident_end(bytes: &[u8], start: usize) -> (usize, u8) {
        let len = bytes.len();
        let mut end = start + 1;
        while end < len {
            let cls = IDENT_CONT[bytes[end] as usize];
            if cls != 1 {
                return (end, cls);
            }
            end += 1;
        }
        (end, 0)
    }

    /// Lexes the next token into `out`, skipping whitespace and comments first.
    pub(crate) fn next_token_into(&mut self, out: &mut Token) -> Result<(), JsError> {
        let bytes = self.bytes;
        let len = bytes.len();
        let mut pos = self.pos as usize;
        let mut line_terminator_before = false;
        macro_rules! punct1 {
            ($p:expr, $start:expr) => {{
                pos = $start + 1;
                TokenKind::Punct($p)
            }};
        }
        macro_rules! punct_ext {
            ($p:expr, $pat:pat, $start:expr) => {{
                if matches!(bytes.get($start + 1).copied(), $pat) {
                    self.lex_punct_slow_into($start, $p, line_terminator_before, out);
                    return Ok(());
                }
                punct1!($p, $start)
            }};
        }
        loop {
            if pos >= len {
                self.pos = len as u32;
                out.span = Span::new(self.pos, self.pos);
                out.kind = TokenKind::Eof;
                out.line_terminator_before = line_terminator_before;
                return Ok(());
            }
            let b = bytes[pos];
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
                return self.lex_token_slow_into(pos, line_terminator_before, out);
            }
            let start = pos;
            let kind = if ident::is_ascii_ident_start(b) {
                let (end, stop_cls) = Self::scan_ident_end(bytes, start);
                if stop_cls == 2 {
                    return self.lex_token_slow_into(start, line_terminator_before, out);
                }
                pos = end;
                if ident::maybe_keyword(b, end - start) {
                    match ident::keyword_checked(&bytes[start..end]) {
                        Some(kw) => TokenKind::Keyword(kw),
                        None => TokenKind::Ident { has_escape: false },
                    }
                } else {
                    TokenKind::Ident { has_escape: false }
                }
            } else {
                match b {
                    b'{' => punct1!(Punct::LBrace, start),
                    b'}' => punct1!(Punct::RBrace, start),
                    b'(' => punct1!(Punct::LParen, start),
                    b')' => punct1!(Punct::RParen, start),
                    b'[' => punct1!(Punct::LBracket, start),
                    b']' => punct1!(Punct::RBracket, start),
                    b';' => punct1!(Punct::Semicolon, start),
                    b',' => punct1!(Punct::Comma, start),
                    b':' => punct1!(Punct::Colon, start),
                    b'~' => punct1!(Punct::Tilde, start),
                    b'.' => match bytes.get(start + 1).copied() {
                        Some(b'0'..=b'9') => {
                            return self.lex_token_slow_into(start, line_terminator_before, out);
                        }
                        Some(b'.') => {
                            self.lex_punct_slow_into(
                                start,
                                Punct::Dot,
                                line_terminator_before,
                                out,
                            );
                            return Ok(());
                        }
                        _ => punct1!(Punct::Dot, start),
                    },
                    b'/' if matches!(bytes.get(start + 1), Some(b'/' | b'*')) => {
                        self.skip_trivia_slow_from(start, line_terminator_before)?;
                        line_terminator_before = self.trivia_line_term;
                        pos = self.pos as usize;
                        continue;
                    }
                    b'/' => punct_ext!(Punct::Slash, Some(b'='), start),
                    b'-' if bytes.get(start + 1) == Some(&b'-')
                        && bytes.get(start + 2) == Some(&b'>') =>
                    {
                        self.skip_trivia_slow_from(start, line_terminator_before)?;
                        line_terminator_before = self.trivia_line_term;
                        pos = self.pos as usize;
                        if pos != start {
                            continue;
                        }
                        punct_ext!(Punct::Minus, Some(b'-' | b'='), start)
                    }
                    b'-' => punct_ext!(Punct::Minus, Some(b'-' | b'='), start),
                    b'<' if bytes.get(start + 1) == Some(&b'!')
                        && bytes.get(start..start + 4) == Some(b"<!--") =>
                    {
                        self.skip_trivia_slow_from(start, line_terminator_before)?;
                        line_terminator_before = self.trivia_line_term;
                        pos = self.pos as usize;
                        if pos != start {
                            continue;
                        }
                        punct_ext!(Punct::Lt, Some(b'<' | b'='), start)
                    }
                    b'<' => punct_ext!(Punct::Lt, Some(b'<' | b'='), start),
                    b'#' if start == 0 && bytes.get(1) == Some(&b'!') => {
                        self.skip_trivia_slow_from(start, line_terminator_before)?;
                        line_terminator_before = self.trivia_line_term;
                        pos = self.pos as usize;
                        continue;
                    }
                    b if b >= 0x80 => {
                        self.skip_trivia_slow_from(start, line_terminator_before)?;
                        line_terminator_before = self.trivia_line_term;
                        pos = self.pos as usize;
                        if pos != start {
                            continue;
                        }
                        return self.lex_token_slow_into(start, line_terminator_before, out);
                    }
                    b'=' => punct_ext!(Punct::Assign, Some(b'=' | b'>'), start),
                    b'+' => punct_ext!(Punct::Plus, Some(b'+' | b'='), start),
                    b'*' => punct_ext!(Punct::Star, Some(b'*' | b'='), start),
                    b'%' => punct_ext!(Punct::Percent, Some(b'='), start),
                    b'!' => punct_ext!(Punct::Not, Some(b'='), start),
                    b'>' => punct_ext!(Punct::Gt, Some(b'>' | b'='), start),
                    b'&' => punct_ext!(Punct::BitAnd, Some(b'&' | b'='), start),
                    b'|' => punct_ext!(Punct::BitOr, Some(b'|' | b'='), start),
                    b'^' => punct_ext!(Punct::BitXor, Some(b'='), start),
                    b'?' => punct_ext!(Punct::Question, Some(b'?' | b'.'), start),
                    _ => return self.lex_token_slow_into(start, line_terminator_before, out),
                }
            };
            self.pos = pos as u32;
            out.span = Span::new(start as u32, pos as u32);
            out.kind = kind;
            out.line_terminator_before = line_terminator_before;
            return Ok(());
        }
    }

    #[cold]
    #[inline(never)]
    fn lex_token_slow_into(
        &mut self,
        start: usize,
        line_terminator_before: bool,
        out: &mut Token,
    ) -> Result<(), JsError> {
        self.pos = start as u32;
        let b = self.bytes[start];
        let kind = match b {
            b'"' | b'\'' => strings::lex_string(self, start)?,
            b'`' => strings::lex_template_start(self, start)?,
            b'0'..=b'9' => literals::lex_number(self, start)?,
            b'.' if self.bytes.get(start + 1).is_some_and(u8::is_ascii_digit) => {
                literals::lex_number(self, start)?
            }
            b if b == b'#' || b == b'\\' || ident::is_ascii_ident_start(b) => {
                let (end, kind) = ident::lex_ident(start, self.source, self.bytes, b == b'#')?;
                self.pos = end as u32;
                kind
            }
            b if b >= 0x80 => {
                let ch = self.source[start..].chars().next().unwrap_or('\0');
                if ident::is_ident_start_char(ch) {
                    let (end, kind) = ident::lex_ident(start, self.source, self.bytes, false)?;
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
            _ => {
                let Some((base, _)) = PUNCT_START[b as usize] else {
                    return Err(syntax_at("Invalid or unexpected token", start, start + 1));
                };
                self.lex_punct_slow_into(start, base, line_terminator_before, out);
                return Ok(());
            }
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
    fn lex_punct_slow_into(
        &mut self,
        start: usize,
        base: Punct,
        line_terminator_before: bool,
        out: &mut Token,
    ) {
        let bytes = self.bytes;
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
        out.kind = TokenKind::Punct(punct);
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
        let bytes = self.bytes;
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
    fn skip_trivia_slow_from(
        &mut self,
        start: usize,
        mut had_line_term: bool,
    ) -> Result<(), JsError> {
        let bytes = self.bytes;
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

    /// True when `source[..end]` holds only whitespace and line-free block comments.
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn first_line_trivia_only(&self, end: usize) -> bool {
        let bytes = &self.bytes[..end];
        let mut pos = 0usize;
        while pos < end {
            let b = bytes[pos];
            if TRIVIA_START[b as usize] == 1 {
                pos += 1;
            } else if b == b'/' && bytes.get(pos + 1) == Some(&b'*') {
                let body_start = pos + 2;
                let Some(rel) = find_block_comment_end(&bytes[body_start..]) else {
                    return false;
                };
                if swar::has_line_terminator(&bytes[body_start..body_start + rel]) {
                    return false;
                }
                pos = body_start + rel + 2;
            } else if b >= 0x80 {
                let ch = self.source[pos..].chars().next().unwrap_or('\0');
                if !is_whitespace_char(ch) {
                    return false;
                }
                pos += ch.len_utf8();
            } else {
                return false;
            }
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
    fn hashbang_requires_source_start() {
        let mut lexer = Lexer::new("#! comment\n1");
        let token = lexer.next_token().ok().expect("hashbang at offset zero");
        assert_eq!(
            token.kind,
            TokenKind::Number {
                legacy_octal: false
            }
        );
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
            let token = lexer.next_token().ok().expect("string should lex");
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
        let first = lexer.next_token().ok().expect("first number");
        assert_eq!(
            first.kind,
            TokenKind::Number {
                legacy_octal: false
            }
        );
        assert_eq!(lexer.number_value, 1.5);
        let state = lexer.state();
        let second = lexer.next_token().ok().expect("second number");
        assert_eq!(
            second.kind,
            TokenKind::Number {
                legacy_octal: false
            }
        );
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
            let token = Lexer::new(kw).next_token().ok().expect(kw);
            assert!(matches!(token.kind, TokenKind::Keyword(_)), "{kw}");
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
            let token = Lexer::new(ident).next_token().ok().expect(ident);
            assert_eq!(
                token.kind,
                TokenKind::Ident { has_escape: false },
                "{ident}"
            );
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
