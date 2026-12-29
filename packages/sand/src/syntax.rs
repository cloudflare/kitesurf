// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Syntax Level 3 flat-arena zero-copy tokenizer and stylesheet parser.

pub(crate) mod fast_scan;
pub mod parser;
pub(crate) mod sheet_cutter;
pub mod tokenizer;

pub use fast_scan::stream::{SheetBuilder, SheetIndex};
pub use fast_scan::{
    scan_leading_namespaces, scan_stylesheet_fast, scan_stylesheet_fast_streaming,
    scan_stylesheet_fast_streaming_filtered, FastRule,
};
pub use parser::{parse_declaration_list, parse_stylesheet, parse_stylesheet_filtered};
pub use sheet_cutter::SheetCutter;
pub use tokenizer::{normalize_value, tokenize, unescape_css};

/// Byte-offset span into the stylesheet source string.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    #[inline]
    pub const fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.start >= self.end
    }

    /// Safely slice into src, clamping out-of-bounds or non-UTF-8 offsets.
    #[inline]
    pub fn slice(self, src: &str) -> &str {
        let len = src.len();
        let mut s = (self.start as usize).min(len);
        let mut e = (self.end as usize).min(len);
        if s >= e {
            return "";
        }
        while s < e && !src.is_char_boundary(s) {
            s += 1;
        }
        while e > s && !src.is_char_boundary(e) {
            e -= 1;
        }
        src.get(s..e).unwrap_or("")
    }
}

/// Compact token discriminator (zero heap strings per token).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TokenKind {
    Ident,
    Function,
    AtKeyword,
    Hash {
        is_id: bool,
    },
    String,
    BadString,
    Url,
    BadUrl,
    Delim(char),
    Number {
        value: f32,
        is_int: bool,
    },
    Percentage(f32),
    Dimension {
        value: f32,
        unit_start: u32,
        unit_end: u32,
    },
    Whitespace,
    Cdo,
    Cdc,
    Colon,
    Semicolon,
    Comma,
    LBracket,
    RBracket,
    LParen,
    RParen,
    LBrace,
    RBrace,
    Eof,
}

/// Zero-copy token pointing into the CSS source buffer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

/// Parsed stylesheet using a flat declaration arena.
#[derive(Clone, Debug, Default)]
pub struct Stylesheet {
    pub rules: Vec<Rule>,
    pub decls: Vec<RawDecl>,
}

/// Top-level or nested CSS rule.
#[derive(Clone, Debug)]
pub enum Rule {
    Style(StyleRule),
    At(AtRule),
}

/// Qualified style rule referencing a slice of Stylesheet::decls.
#[derive(Clone, Debug)]
pub struct StyleRule {
    pub selector_span: Span,
    pub decl_start: u32,
    pub decl_len: u32,
    pub nested_rules: Vec<Rule>,
}

/// At-rule with optional block parsed into nested rules and/or declarations.
#[derive(Clone, Debug)]
pub struct AtRule {
    pub name_span: Span,
    pub prelude_span: Span,
    pub block_span: Option<Span>,
    pub nested_rules: Vec<Rule>,
    pub decl_start: u32,
    pub decl_len: u32,
}

/// Raw property declaration referencing spans in the stylesheet source.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RawDecl {
    pub name_span: Span,
    pub value_span: Span,
    pub important: bool,
}
