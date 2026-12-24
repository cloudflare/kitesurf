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
#[derive(Clone, Copy, Debug)]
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

#[inline]
fn find_block_comment_end(body: &[u8]) -> Option<usize> {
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
    pub(crate) bytes: &'a [u8],
    pub(crate) pos: u32,
    forbid_html_comments: bool,
}

impl<'a> Lexer<'a> {
    /// Creates a lexer positioned at the start of `source`.
    pub fn new(source: &'a str) -> Self {
        Self {
            source,
            bytes: source.as_bytes(),
            pos: 0,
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
        LexerState { pos: self.pos }
    }

    /// Restores a previously captured position.
    #[inline]
    pub fn restore(&mut self, state: LexerState) {
        self.pos = state.pos;
    }

    /// Lexes the next token into `out`, skipping whitespace and comments first.
    pub(crate) fn next_token_into(&mut self, out: &mut Token) -> Result<(), JsError> {
        let bytes = self.bytes;
        let len = bytes.len();
        let mut pos = self.pos as usize;
        let mut line_terminator_before = false;
        let b = loop {
            if pos >= len {
                self.pos = len as u32;
                out.kind = TokenKind::Eof;
                out.span = Span::new(self.pos, self.pos);
                out.line_terminator_before = line_terminator_before;
                return Ok(());
            }
            let cur = bytes[pos];
            if cur == b' ' {
                if bytes.get(pos + 1) == Some(&b' ') {
                    pos += swar::swar_skip_spaces(&bytes[pos..]);
                } else {
                    pos += 1;
                }
                continue;
            }
            if cur == b'\n' {
                line_terminator_before = true;
                pos += 1;
                continue;
            }
            let f = TRIVIA_START[cur as usize];
            if f == 0 {
                break cur;
            }
            if f == 1 {
                pos += 1;
                continue;
            }
            if f == 3 {
                line_terminator_before = true;
                if cur == b'\r' && bytes.get(pos + 1) == Some(&b'\n') {
                    pos += 2;
                } else {
                    pos += 1;
                }
                continue;
            }
            if !self.starts_comment_or_unicode(pos, cur, line_terminator_before) {
                break cur;
            }
            let before = pos;
            self.pos = pos as u32;
            self.skip_trivia_slow(&mut line_terminator_before)?;
            pos = self.pos as usize;
            if pos == before {
                break cur;
            }
        };
        let start = pos;
        macro_rules! slow {
            () => {{
                self.pos = start as u32;
                let kind = self.lex_token_slow(start)?;
                pos = self.pos as usize;
                kind
            }};
        }
        macro_rules! punct1 {
            ($p:expr) => {{
                pos = start + 1;
                TokenKind::Punct($p)
            }};
        }
        macro_rules! punct_ext {
            ($p:expr, $pat:pat) => {{
                if matches!(bytes.get(start + 1).copied(), $pat) {
                    let (punct, consumed) = lex_punct(bytes, start, $p);
                    pos = start + consumed;
                    TokenKind::Punct(punct)
                } else {
                    punct1!($p)
                }
            }};
        }
        let kind = if ident::is_ascii_ident_start(b) {
            let mut end = start + 1;
            end += swar::ascii_ident_continue_len(&bytes[end..]);
            if bytes.get(end).is_some_and(|&c| c == b'\\' || c >= 0x80) {
                slow!()
            } else {
                pos = end;
                if !ident::maybe_keyword(b, end - start) {
                    TokenKind::Ident { has_escape: false }
                } else {
                    ident::keyword_or_ident(&bytes[start..end])
                }
            }
        } else {
            match b {
                b'{' => punct1!(Punct::LBrace),
                b'}' => punct1!(Punct::RBrace),
                b'(' => punct1!(Punct::LParen),
                b')' => punct1!(Punct::RParen),
                b'[' => punct1!(Punct::LBracket),
                b']' => punct1!(Punct::RBracket),
                b';' => punct1!(Punct::Semicolon),
                b',' => punct1!(Punct::Comma),
                b':' => punct1!(Punct::Colon),
                b'~' => punct1!(Punct::Tilde),
                b'.' => match bytes.get(start + 1).copied() {
                    Some(b'0'..=b'9') => slow!(),
                    Some(b'.') => {
                        let (punct, consumed) = lex_punct(bytes, start, Punct::Dot);
                        pos = start + consumed;
                        TokenKind::Punct(punct)
                    }
                    _ => punct1!(Punct::Dot),
                },
                b'=' => punct_ext!(Punct::Assign, Some(b'=' | b'>')),
                b'+' => punct_ext!(Punct::Plus, Some(b'+' | b'=')),
                b'-' => punct_ext!(Punct::Minus, Some(b'-' | b'=')),
                b'*' => punct_ext!(Punct::Star, Some(b'*' | b'=')),
                b'/' => punct_ext!(Punct::Slash, Some(b'=')),
                b'%' => punct_ext!(Punct::Percent, Some(b'=')),
                b'!' => punct_ext!(Punct::Not, Some(b'=')),
                b'<' => punct_ext!(Punct::Lt, Some(b'<' | b'=')),
                b'>' => punct_ext!(Punct::Gt, Some(b'>' | b'=')),
                b'&' => punct_ext!(Punct::BitAnd, Some(b'&' | b'=')),
                b'|' => punct_ext!(Punct::BitOr, Some(b'|' | b'=')),
                b'^' => punct_ext!(Punct::BitXor, Some(b'=')),
                b'?' => punct_ext!(Punct::Question, Some(b'?' | b'.')),
                _ => slow!(),
            }
        };
        self.pos = pos as u32;
        let end = pos as u32;
        let span = match kind {
            TokenKind::TemplateNoSub => Span::new(start as u32 + 1, end.saturating_sub(1)),
            TokenKind::TemplateHead => Span::new(start as u32 + 1, end.saturating_sub(2)),
            _ => Span::new(start as u32, end),
        };
        out.kind = kind;
        out.span = span;
        out.line_terminator_before = line_terminator_before;
        Ok(())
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
    fn skip_trivia_slow(&mut self, had_line_term: &mut bool) -> Result<(), JsError> {
        let bytes = self.bytes;
        let len = bytes.len();
        let mut pos = self.pos as usize;
        loop {
            while pos < len {
                let f = TRIVIA_START[bytes[pos] as usize];
                if f == 1 {
                    pos += 1;
                } else if f == 3 {
                    *had_line_term = true;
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
                        *had_line_term = true;
                    }
                    pos += 2 + rel + 2;
                }
                b'<' | b'-' if self.starts_comment_or_unicode(pos, b, *had_line_term) => {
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
                    *had_line_term = false;
                }
                _ if b >= 0x80 => {
                    let Some(ch) = self.source[pos..].chars().next() else {
                        break;
                    };
                    if is_line_terminator_char(ch) {
                        *had_line_term = true;
                    } else if !is_whitespace_char(ch) {
                        break;
                    }
                    pos += ch.len_utf8();
                }
                _ => break,
            }
        }
        self.pos = pos as u32;
        Ok(())
    }

    /// True when `source[..end]` holds only whitespace and line-free block comments.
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

    #[cold]
    #[inline(never)]
    fn lex_token_slow(&mut self, start: usize) -> Result<TokenKind, JsError> {
        let b = self.bytes[start];
        match b {
            b'"' | b'\'' => strings::lex_string(self, start),
            b'`' => strings::lex_template_start(self, start),
            b'0'..=b'9' => literals::lex_number(self, start),
            b'.' if self.bytes.get(start + 1).is_some_and(u8::is_ascii_digit) => {
                literals::lex_number(self, start)
            }
            b if b == b'#' || b == b'\\' || ident::is_ascii_ident_start(b) => {
                let (end, kind) = ident::lex_ident(start, self.source, self.bytes, b == b'#')?;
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
                    self.pos = (start + ch.len_utf8()) as u32;
                    Err(syntax_at(
                        "Invalid or unexpected token",
                        start,
                        self.pos as usize,
                    ))
                }
            }
            _ => {
                let Some((base, _)) = PUNCT_START[b as usize] else {
                    return Err(syntax_at("Invalid or unexpected token", start, start + 1));
                };
                let (kind, consumed) = lex_punct(self.bytes, start, base);
                self.pos = (start + consumed) as u32;
                Ok(TokenKind::Punct(kind))
            }
        }
    }

    /// Re-lexes a RegExp literal starting at the current position (a `/`).
    #[optimize(size)]
    pub fn lex_regexp(&mut self) -> Result<Token, JsError> {
        let start = self.pos as usize;
        let token = literals::lex_regexp(self)?;
        let TokenKind::RegExp { flags, pattern_end } = token.kind else {
            return Ok(token);
        };
        let pattern = &self.source[start + 1..pattern_end as usize];
        crate::builtins::regexp_cache::validate_literal(pattern, flags).map_err(|error| {
            let (kind, message, _, _) = error.into_parts();
            JsError::new(kind, message).with_span(token.span)
        })?;
        Ok(token)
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

fn lex_punct(bytes: &[u8], start: usize, base: Punct) -> (Punct, usize) {
    let b = bytes[start];
    let Some(&next) = bytes.get(start + 1) else {
        return (base, 1);
    };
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
        (b'?', b'?') => third_eq(bytes, start, Punct::QuestionQuestion, Punct::NullishAssign),
        (b'?', b'.') if !bytes.get(start + 2).is_some_and(u8::is_ascii_digit) => {
            (Punct::QuestionDot, 2)
        }
        _ => (base, 1),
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
                value: 1.0,
                legacy_octal: false,
            }
        );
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
}
