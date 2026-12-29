// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Byte/UTF-8 ES2025 lexer with SWAR ASCII fast paths and context re-lexing.

mod ident;
mod literals;
mod strings;
mod swar;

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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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
    BigInt,
    String,
    TemplateNoSub,
    TemplateHead,
    TemplateMiddle,
    TemplateTail,
}

/// Token with source span and automatic-semicolon-insertion flag.
#[derive(Clone, Copy, Debug)]
pub struct Token {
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
    pub(crate) pos: u32,
    forbid_html_comments: bool,
    /// Start of the first thing that is not first-line trivia, once a `-->` has searched for it.
}

impl<'a> Lexer<'a> {
    /// Creates a lexer positioned at the start of `source`.
    pub fn new(source: &'a str) -> Self {
        Self {
            source,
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
    }

    /// Restores a previously captured position.
    #[inline]
    pub fn restore(&mut self, state: LexerState) {
        self.pos = state.pos;
    /// Lexes the next token into `out`, skipping whitespace and comments first.
    pub(crate) fn next_token_into(&mut self, out: &mut Token) -> Result<(), JsError> {
        let len = bytes.len();
        let mut pos = self.pos as usize;
        let mut line_terminator_before = false;
            if pos >= len {
                self.pos = len as u32;
                out.span = Span::new(self.pos, self.pos);
                out.line_terminator_before = line_terminator_before;
                return Ok(());
            }
                    pos += 1;
                }
            }
                pos = end;
            }
        };
        let span = match kind {
            TokenKind::TemplateNoSub => Span::new(start as u32 + 1, end.saturating_sub(1)),
            TokenKind::TemplateHead => Span::new(start as u32 + 1, end.saturating_sub(2)),
            _ => Span::new(start as u32, end),
        };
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
        let len = bytes.len();
        loop {
            while pos < len {
                let f = TRIVIA_START[bytes[pos] as usize];
                if f == 1 {
                    pos += 1;
                } else if f == 3 {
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
                        return Err(syntax_at("Unterminated comment", pos, len));
                    };
                    if swar::has_line_terminator(&body[..rel]) {
                    }
                    pos += 2 + rel + 2;
                }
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
                }
                _ if b >= 0x80 => {
                    let Some(ch) = self.source[pos..].chars().next() else {
                        break;
                    };
                    if is_line_terminator_char(ch) {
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

    /// True when `source[..end]` holds only whitespace and line-free block comments. The answer
    /// is false for every later `end` once it is false, so repeated calls stay linear.
    #[optimize(size)]
    fn first_line_trivia_only(&self, end: usize) -> bool {
        if end > self.first_line_trivia_end.get() {
            return false;
        }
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
        let start = self.pos as usize;
        let pattern = &self.source[start + 1..pattern_end as usize];
        crate::builtins::regexp_cache::validate_literal(pattern, flags).map_err(|error| {
            let (kind, message, _, _) = error.into_parts();
            JsError::new(kind, message).with_span(token.span)
        })?;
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
        let first = lexer.next_token().expect("first number");
        let second = lexer.next_token().expect("second number");
            let token = Lexer::new(kw).next_token().expect(kw);
            let token = Lexer::new(ident).next_token().expect(ident);
}
