// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Stylesheet and declaration-list parser with bounded recursion and recovery.

use super::tokenizer::with_tokens;
use super::{AtRule, RawDecl, Rule, Span, StyleRule, Stylesheet, Token, TokenKind};
use crate::limits::StyleLimits;

const DECL_AT_RULES: [&str; 6] = [
    "@font-face",
    "@page",
    "@property",
    "@counter-style",
    "@font-palette-values",
    "@viewport",
];

fn is_decl_at_rule(name: &str) -> bool {
    DECL_AT_RULES.iter().any(|r| name.eq_ignore_ascii_case(r))
}

fn update_delims(kind: TokenKind, paren: &mut u32, bracket: &mut u32, brace: &mut u32) {
    match kind {
        TokenKind::LParen | TokenKind::Function => *paren = paren.saturating_add(1),
        TokenKind::RParen => *paren = paren.saturating_sub(1),
        TokenKind::LBracket => *bracket = bracket.saturating_add(1),
        TokenKind::RBracket => *bracket = bracket.saturating_sub(1),
        TokenKind::LBrace => *brace = brace.saturating_add(1),
        TokenKind::RBrace => *brace = brace.saturating_sub(1),
        _ => {}
    }
}

fn has_top_level_bang_in(tokens: &[Token], lo: usize, hi: usize) -> bool {
    let (mut paren, mut bracket, mut brace) = (0u32, 0u32, 0u32);
    for token in &tokens[lo..hi] {
        let kind = token.kind;
        if paren == 0 && bracket == 0 && brace == 0 && kind == TokenKind::Delim('!') {
            return true;
        }
        update_delims(kind, &mut paren, &mut bracket, &mut brace);
    }
    false
}

fn strip_important_in(src: &str, tokens: &[Token], lo: usize, hi: usize) -> (usize, bool) {
    let mut end = hi;
    while end > lo && tokens[end - 1].kind == TokenKind::Whitespace {
        end -= 1;
    }
    if end == lo {
        return (hi, false);
    }
    let ident_index = end - 1;
    let is_important = tokens[ident_index].kind == TokenKind::Ident
        && tokens[ident_index]
            .span
            .slice(src)
            .eq_ignore_ascii_case("important");
    if !is_important {
        return (hi, false);
    }
    let mut bang_end = ident_index;
    while bang_end > lo && tokens[bang_end - 1].kind == TokenKind::Whitespace {
        bang_end -= 1;
    }
    if bang_end == lo || tokens[bang_end - 1].kind != TokenKind::Delim('!') {
        return (hi, false);
    }
    (bang_end - 1, true)
}

fn trimmed_span_in(tokens: &[Token], lo: usize, hi: usize) -> Span {
    let mut start = lo;
    while start < hi && tokens[start].kind == TokenKind::Whitespace {
        start += 1;
    }
    let mut end = hi;
    while end > start && tokens[end - 1].kind == TokenKind::Whitespace {
        end -= 1;
    }
    if start >= end {
        let pos = tokens.get(lo).map_or(0, |token| token.span.start);
        return Span::new(pos, pos);
    }
    Span::new(tokens[start].span.start, tokens[end - 1].span.end)
}

/// Strip a trailing important marker from a value and refuse any other top-level bang.
pub(crate) fn strip_important_value<'a>(src: &'a str, limits: &StyleLimits) -> Option<&'a str> {
    with_tokens(src, limits, |tokens, truncated| {
        if truncated {
            return None;
        }
        let hi = tokens.len().checked_sub(1)?;
        let (end, _) = strip_important_in(src, tokens, 0, hi);
        if has_top_level_bang_in(tokens, 0, end) {
            return None;
        }
        let value = trimmed_span_in(tokens, 0, end).slice(src);
        (!value.is_empty()).then_some(value)
    })
}

pub fn parse_stylesheet(src: &str, limits: &StyleLimits) -> Stylesheet {
    parse_stylesheet_filtered(src, limits, &mut |_: &str, _: &str| true)
}

pub fn parse_stylesheet_filtered(
    src: &str,
    limits: &StyleLimits,
    keep_at: &mut dyn FnMut(&str, &str) -> bool,
) -> Stylesheet {
    with_tokens(src, limits, |tokens, truncated| {
        let mut parser = Parser {
            src,
            tokens,
            limits,
            keep_at,
            decls: Vec::with_capacity((tokens.len() / 8).min(4096)),
            pos: 0,
            decl_scratch: Vec::new(),
        };
        let mut rules = Vec::with_capacity((tokens.len() / 16).min(1024));
        parser.parse_rule_list(&mut rules, 0, None, false);
        Stylesheet {
            rules,
            decls: parser.decls,
            truncated,
        }
    })
}

fn parse_declaration_list_slice(src: &str, limits: &StyleLimits, tokens: &[Token]) -> Vec<RawDecl> {
    let mut keep_all = |_: &str, _: &str| true;
    let mut parser = Parser {
        src,
        tokens,
        limits,
        keep_at: &mut keep_all,
        decls: Vec::with_capacity((tokens.len() / 8).min(4096)),
        pos: 0,
        decl_scratch: Vec::new(),
    };
    parser.parse_decl_block(false);
    parser.decls
}

pub fn parse_declaration_list(src: &str, limits: &StyleLimits) -> Vec<RawDecl> {
    with_tokens(src, limits, |tokens, _| {
        parse_declaration_list_slice(src, limits, tokens)
    })
}

/// Same as `parse_declaration_list`, reusing `tokens` as the token buffer.
pub fn parse_declaration_list_into(
    src: &str,
    limits: &StyleLimits,
    tokens: &mut Vec<Token>,
) -> Vec<RawDecl> {
    let _ = super::tokenizer::tokenize_into(src, limits, tokens);
    parse_declaration_list_slice(src, limits, tokens.as_slice())
}

struct Parser<'a> {
    src: &'a str,
    tokens: &'a [Token],
    limits: &'a StyleLimits,
    keep_at: &'a mut dyn FnMut(&str, &str) -> bool,
    decls: Vec<RawDecl>,
    decl_scratch: Vec<Vec<RawDecl>>,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn eof_span(&self) -> Span {
        let end = self.src.len().min(u32::MAX as usize) as u32;
        Span::new(end, end)
    }
    fn kind_at(&self, index: usize) -> TokenKind {
        self.tokens
            .get(index)
            .map(|t| t.kind)
            .unwrap_or(TokenKind::Eof)
    }
    fn kind(&self) -> TokenKind {
        self.kind_at(self.pos)
    }
    fn span_at(&self, index: usize) -> Span {
        self.tokens
            .get(index)
            .map(|t| t.span)
            .unwrap_or_else(|| self.eof_span())
    }

    fn bump(&mut self) -> Token {
        let token = self.tokens.get(self.pos).copied();
        self.pos = self.pos.saturating_add(1);
        token.unwrap_or(Token {
            kind: TokenKind::Eof,
            span: self.eof_span(),
        })
    }

    fn skip_trivia(&mut self) {
        while matches!(
            self.kind(),
            TokenKind::Whitespace | TokenKind::Cdo | TokenKind::Cdc
        ) {
            self.pos += 1;
        }
    }

    fn consume_rbrace(&mut self) -> Option<u32> {
        if self.kind() != TokenKind::RBrace {
            return None;
        }
        Some(self.bump().span.end)
    }

    // Iteratively skips a block body, leaving its closing brace unconsumed.
    fn skip_block_body(&mut self) {
        let mut depth = 0u32;
        loop {
            let kind = self.kind();
            if kind == TokenKind::Eof {
                return;
            }
            if kind == TokenKind::RBrace {
                if depth == 0 {
                    return;
                }
                depth -= 1;
            } else if kind == TokenKind::LBrace {
                depth = depth.saturating_add(1);
            }
            self.pos += 1;
        }
    }

    #[cold]
    fn skip_at_depth_limit(&mut self, in_block: bool) {
        if in_block {
            self.skip_block_body();
        } else {
            self.pos = self.tokens.len();
        }
    }

    #[cold]
    fn skip_empty_style_block(&mut self) {
        self.skip_block_body();
        self.consume_rbrace();
    }

    fn parse_rule_list(
        &mut self,
        out: &mut Vec<Rule>,
        depth: u16,
        mut own_decls: Option<&mut Vec<RawDecl>>,
        in_block: bool,
    ) {
        if depth >= self.limits.max_nesting_depth {
            self.skip_at_depth_limit(in_block);
            return;
        }
        loop {
            self.skip_trivia();
            match self.kind() {
                TokenKind::Eof => return,
                TokenKind::RBrace if in_block => return,
                TokenKind::AtKeyword => self.parse_at_rule(out, depth, false),
                _ if own_decls.is_some() && !self.looks_like_nested_rule() => {
                    if let Some(target) = own_decls.as_deref_mut() {
                        self.parse_decl_item_into(target);
                    }
                }
                _ => self.parse_style_into(out, depth, in_block),
            }
        }
    }

    fn parse_style_into(&mut self, out: &mut Vec<Rule>, depth: u16, in_block: bool) {
        if let Some(rule) = self.parse_style_rule(depth, in_block) {
            out.push(rule);
        }
    }

    fn parse_implicit_style_decl(&mut self, out: &mut Vec<Rule>) {
        let before = self.pos;
        let at = self.span_at(self.pos).start;
        let decl_start = self.decls.len() as u32;
        if let Some(decl) = self.parse_declaration() {
            self.decls.push(decl);
        }
        let decl_len = (self.decls.len() as u32).saturating_sub(decl_start);
        if self.kind() == TokenKind::Semicolon || self.pos == before {
            self.pos += 1;
        }
        if decl_len > 0 {
            out.push(Rule::Style(StyleRule {
                selector_span: Span::new(at, at),
                decl_start,
                decl_len,
                nested_rules: Vec::new(),
            }));
        }
    }

    fn parse_style_body(
        &mut self,
        out: &mut Vec<Rule>,
        mut own_decls: Option<&mut Vec<RawDecl>>,
        depth: u16,
    ) {
        if depth >= self.limits.max_nesting_depth {
            self.skip_at_depth_limit(true);
            return;
        }
        let mut before_nested = own_decls.is_some();
        loop {
            self.skip_trivia();
            match self.kind() {
                TokenKind::Eof | TokenKind::RBrace => return,
                TokenKind::AtKeyword => {
                    before_nested = false;
                    self.parse_at_rule(out, depth, true);
                }
                _ if !self.looks_like_nested_rule() => match own_decls.as_deref_mut() {
                    Some(target) if before_nested => self.parse_decl_item_into(target),
                    _ => self.parse_implicit_style_decl(out),
                },
                _ => {
                    before_nested = false;
                    self.parse_style_into(out, depth, true);
                }
            }
        }
    }

    fn parse_decl_item_into(&mut self, target: &mut Vec<RawDecl>) {
        let before = self.pos;
        if let Some(decl) = self.parse_declaration() {
            target.push(decl);
        }
        if self.kind() == TokenKind::Semicolon || self.pos == before {
            self.pos += 1;
        }
    }

    fn parse_decl_item(&mut self) {
        let before = self.pos;
        if let Some(decl) = self.parse_declaration() {
            self.decls.push(decl);
        }
        if self.kind() == TokenKind::Semicolon || self.pos == before {
            self.pos += 1;
        }
    }

    fn parse_decl_block(&mut self, in_block: bool) {
        loop {
            self.skip_trivia();
            match self.kind() {
                TokenKind::Eof => return,
                TokenKind::Semicolon => self.pos += 1,
                TokenKind::RBrace if in_block => return,
                TokenKind::RBrace => self.pos += 1,
                _ => self.parse_decl_item(),
            }
        }
    }

    fn looks_like_nested_rule(&self) -> bool {
        let is_custom_property = matches!(self.kind(), TokenKind::Ident)
            && self.span_at(self.pos).slice(self.src).starts_with("--");
        if is_custom_property {
            return false;
        }
        self.has_block_before_semicolon()
    }

    fn has_block_before_semicolon(&self) -> bool {
        let mut index = self.pos;
        let (mut paren, mut bracket, mut brace) = (0u32, 0u32, 0u32);
        loop {
            let kind = self.kind_at(index);
            let flat = paren == 0 && bracket == 0 && brace == 0;
            match kind {
                TokenKind::Eof => return false,
                TokenKind::Semicolon | TokenKind::RBrace if flat => return false,
                TokenKind::LBrace if flat => return true,
                _ => update_delims(kind, &mut paren, &mut bracket, &mut brace),
            }
            index = index.saturating_add(1);
        }
    }

    fn parse_style_rule(&mut self, depth: u16, in_block: bool) -> Option<Rule> {
        let start = self.span_at(self.pos).start;
        let mut end = start;
        let (mut paren, mut bracket, mut brace) = (0u32, 0u32, 0u32);
        loop {
            let kind = self.kind();
            let flat = paren == 0 && bracket == 0;
            match kind {
                TokenKind::Eof => return None,
                TokenKind::RBrace if in_block && flat => return None,
                TokenKind::LBrace if flat => break,
                TokenKind::Semicolon if flat => {
                    self.pos += 1;
                    return None;
                }
                _ => update_delims(kind, &mut paren, &mut bracket, &mut brace),
            }
            if !matches!(kind, TokenKind::Whitespace) {
                end = self.span_at(self.pos).end;
            }
            self.pos += 1;
        }
        let _ = self.bump();
        if end <= start {
            self.skip_empty_style_block();
            return None;
        }
        let mut own_decls = self.decl_scratch.pop().unwrap_or_default();
        own_decls.clear();
        let mut nested = Vec::new();
        self.parse_style_body(&mut nested, Some(&mut own_decls), depth.saturating_add(1));
        let _ = self.consume_rbrace();
        let decl_start = self.decls.len() as u32;
        let decl_len = own_decls.len() as u32;
        self.decls.extend_from_slice(&own_decls);
        own_decls.clear();
        self.decl_scratch.push(own_decls);
        Some(Rule::Style(StyleRule {
            selector_span: Span::new(start, end),
            decl_start,
            decl_len,
            nested_rules: nested,
        }))
    }

    fn statement_at_rule(&self, name_span: Span, prelude_span: Span) -> Rule {
        Rule::At(AtRule {
            name_span,
            prelude_span,
            block_span: None,
            nested_rules: Vec::new(),
            decl_start: self.decls.len() as u32,
            decl_len: 0,
        })
    }

    fn parse_at_rule(&mut self, out: &mut Vec<Rule>, depth: u16, in_style: bool) {
        let name_span = self.bump().span;
        let prelude_start = self.span_at(self.pos).start;
        let mut prelude_end = prelude_start;
        let mut has_block = false;
        let (mut paren, mut bracket, mut brace) = (0u32, 0u32, 0u32);
        loop {
            let kind = self.kind();
            let flat = paren == 0 && bracket == 0;
            match kind {
                TokenKind::Eof => break,
                TokenKind::RBrace if flat => break,
                TokenKind::Semicolon if flat => {
                    self.pos += 1;
                    break;
                }
                TokenKind::LBrace if flat => {
                    has_block = true;
                    break;
                }
                _ => update_delims(kind, &mut paren, &mut bracket, &mut brace),
            }
            if !matches!(kind, TokenKind::Whitespace) {
                prelude_end = self.span_at(self.pos).end;
            }
            self.pos += 1;
        }
        let prelude = Span::new(prelude_start, prelude_end);
        if !has_block {
            out.push(self.statement_at_rule(name_span, prelude));
            return;
        }
        let lbrace = self.bump();
        let name = name_span.slice(self.src);
        let decl_start = self.decls.len() as u32;
        let mut nested = Vec::new();
        if (self.keep_at)(name, prelude.slice(self.src)) {
            let child_depth = depth.saturating_add(1);
            if is_decl_at_rule(name) {
                self.parse_at_decl_block(child_depth);
            } else if in_style {
                self.parse_style_body(&mut nested, None, child_depth);
            } else {
                self.parse_rule_list(&mut nested, child_depth, None, true);
            }
        } else {
            self.skip_block_body();
        }
        let close_end = self.consume_rbrace().unwrap_or(lbrace.span.end);
        let decl_len = (self.decls.len() as u32).saturating_sub(decl_start);
        out.push(Rule::At(AtRule {
            name_span,
            prelude_span: prelude,
            block_span: Some(Span::new(lbrace.span.start, close_end)),
            nested_rules: nested,
            decl_start,
            decl_len,
        }));
    }

    fn parse_at_decl_block(&mut self, depth: u16) {
        if depth >= self.limits.max_nesting_depth {
            self.skip_at_depth_limit(true);
            return;
        }
        self.parse_decl_block(true);
    }

    fn parse_declaration(&mut self) -> Option<RawDecl> {
        let start = self.pos;
        let mut colon: Option<usize> = None;
        let (mut paren, mut bracket, mut brace) = (0u32, 0u32, 0u32);
        loop {
            let kind = self.kind();
            let flat = paren == 0 && bracket == 0 && brace == 0;
            match kind {
                TokenKind::Eof => break,
                TokenKind::Semicolon if flat => break,
                TokenKind::RBrace if flat => break,
                TokenKind::Colon if flat && colon.is_none() => colon = Some(self.pos),
                _ => update_delims(kind, &mut paren, &mut bracket, &mut brace),
            }
            self.pos += 1;
        }
        let end = self.pos;
        let colon = colon?;
        let name_span = self.trimmed_span(start, colon);
        if name_span.is_empty() {
            return None;
        }
        let (value_end, important) = self.strip_important(colon + 1, end);
        if self.has_top_level_bang(colon + 1, value_end) {
            return None;
        }
        let value_span = self.trimmed_span(colon + 1, value_end);
        Some(RawDecl {
            name_span,
            value_span,
            important,
        })
    }

    fn trimmed_span(&self, lo: usize, hi: usize) -> Span {
        let mut start = lo;
        while start < hi && self.kind_at(start) == TokenKind::Whitespace {
            start += 1;
        }
        let mut end = hi;
        while end > start && self.kind_at(end - 1) == TokenKind::Whitespace {
            end -= 1;
        }
        if start >= end {
            let pos = self.span_at(lo.min(self.tokens.len())).start;
            return Span::new(pos, pos);
        }
        Span::new(self.span_at(start).start, self.span_at(end - 1).end)
    }

    fn has_top_level_bang(&self, lo: usize, hi: usize) -> bool {
        has_top_level_bang_in(self.tokens, lo, hi)
    }

    fn strip_important(&self, lo: usize, hi: usize) -> (usize, bool) {
        strip_important_in(self.src, self.tokens, lo, hi)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> StyleLimits {
        StyleLimits::default()
    }

    #[test]
    fn parses_style_rules_and_important() {
        let src = "a, b { color: red !important; width: 10px; }";
        let sheet = parse_stylesheet(src, &limits());
        assert_eq!(sheet.rules.len(), 1);
        let Rule::Style(rule) = &sheet.rules[0] else {
            panic!("expected style rule")
        };
        assert_eq!(rule.selector_span.slice(src), "a, b");
        assert_eq!(rule.decl_len, 2);
        assert_eq!(sheet.decls[0].name_span.slice(src), "color");
        assert_eq!(sheet.decls[0].value_span.slice(src), "red");
        assert!(sheet.decls[0].important);
        assert_eq!(sheet.decls[1].value_span.slice(src), "10px");
        assert!(!sheet.decls[1].important);
    }

    #[test]
    fn parses_at_rules() {
        let src = "@import url(x.css); @media screen { .a { color: blue; } } @layer base { .b { margin: 0; } } @supports (display: grid) { .c { top: 0; } } @scope (.root) { .d { left: 1px; } } @container (min-width: 1px) { .e { right: 2px; } } @keyframes spin { from { opacity: 0; } to { opacity: 1; } } @font-face { font-family: X; src: url(x); }";
        let sheet = parse_stylesheet(src, &limits());
        assert_eq!(sheet.rules.len(), 8);
        let Rule::At(import_rule) = &sheet.rules[0] else {
            panic!("expected import at-rule")
        };
        assert_eq!(import_rule.name_span.slice(src), "@import");
        for index in 1..8 {
            let Rule::At(rule) = &sheet.rules[index] else {
                panic!("expected at-rule")
            };
            assert!(rule.block_span.is_some());
        }
        let Rule::At(font_face) = &sheet.rules[7] else {
            panic!("expected font-face")
        };
        assert_eq!(font_face.name_span.slice(src), "@font-face");
        assert_eq!(font_face.decl_len, 2);
    }

    #[test]
    fn nested_at_rule_keeps_bare_declarations() {
        let src = ".a { @media screen { color: red; } }";
        let sheet = parse_stylesheet(src, &limits());
        let Rule::Style(outer) = &sheet.rules[0] else {
            panic!("expected style rule")
        };
        let Rule::At(media) = &outer.nested_rules[0] else {
            panic!("expected media rule")
        };
        let Rule::Style(inner) = &media.nested_rules[0] else {
            panic!("expected implicit style rule")
        };
        assert_eq!(inner.selector_span.slice(src), "");
        let decl = &sheet.decls[inner.decl_start as usize];
        assert_eq!(decl.name_span.slice(src), "color");
        assert_eq!(decl.value_span.slice(src), "red");
        assert_eq!(inner.decl_len, 1);
    }

    #[test]
    fn trailing_declarations_follow_nested_rules() {
        let src = ".a { & { color: red; } color: blue; }";
        let sheet = parse_stylesheet(src, &limits());
        let Rule::Style(outer) = &sheet.rules[0] else {
            panic!("expected style rule")
        };
        assert_eq!(outer.decl_len, 0);
        assert_eq!(outer.nested_rules.len(), 2);
        let Rule::Style(first) = &outer.nested_rules[0] else {
            panic!("expected nested style rule")
        };
        assert_eq!(first.selector_span.slice(src), "&");
        let Rule::Style(last) = &outer.nested_rules[1] else {
            panic!("expected implicit style rule")
        };
        assert_eq!(last.selector_span.slice(src), "");
        let decl = &sheet.decls[last.decl_start as usize];
        assert_eq!(decl.value_span.slice(src), "blue");
        assert_eq!(last.decl_len, 1);
    }

    #[test]
    fn function_parens_protect_semicolons() {
        let src = ".a { --x: fn(;); color: red; }";
        let sheet = parse_stylesheet(src, &limits());
        let Rule::Style(rule) = &sheet.rules[0] else {
            panic!("expected style rule")
        };
        assert_eq!(rule.decl_len, 2);
        assert_eq!(sheet.decls[0].value_span.slice(src), "fn(;)");
        assert_eq!(sheet.decls[1].name_span.slice(src), "color");
        let decls = parse_declaration_list("--x: fn(;); color: red", &limits());
        assert_eq!(decls.len(), 2);
        assert_eq!(decls[0].value_span.slice("--x: fn(;); color: red"), "fn(;)");
    }

    #[test]
    fn parses_css_nesting() {
        let src = ".a { color: red; & .b { width: 1px; } @media screen { .c { top: 0; } } }";
        let sheet = parse_stylesheet(src, &limits());
        let Rule::Style(outer) = &sheet.rules[0] else {
            panic!("expected style rule")
        };
        assert_eq!(outer.decl_len, 1);
        assert_eq!(outer.nested_rules.len(), 2);
        assert!(matches!(outer.nested_rules[0], Rule::Style(_)));
        assert!(matches!(outer.nested_rules[1], Rule::At(_)));
    }

    #[test]
    fn recovers_from_malformed_input() {
        let src = "} a { color red; width: 2px; } .broken { ;;; } .ok { left: 0; } @media ( { .z { top: 1px; } }";
        let sheet = parse_stylesheet(src, &limits());
        let names: Vec<&str> = sheet
            .rules
            .iter()
            .filter_map(|rule| match rule {
                Rule::Style(style) => Some(style.selector_span.slice(src)),
                Rule::At(_) => None,
            })
            .collect();
        assert!(names.contains(&".ok"));
        assert_eq!(sheet.decls.len(), 2);
    }

    #[test]
    fn parses_declaration_list() {
        let src = "color: red !IMPORTANT; width: calc(1px + (2px)); bad; --x: {a: 1};";
        let decls = parse_declaration_list(src, &limits());
        assert_eq!(decls.len(), 3);
        assert_eq!(decls[0].name_span.slice(src), "color");
        assert_eq!(decls[0].value_span.slice(src), "red");
        assert!(decls[0].important);
        assert_eq!(decls[1].value_span.slice(src), "calc(1px + (2px))");
        assert_eq!(decls[2].name_span.slice(src), "--x");
    }

    #[test]
    fn declaration_list_reuses_the_token_buffer() {
        let src = "color: red !IMPORTANT; width: calc(1px + (2px)); --x: {a: 1};";
        let fresh = parse_declaration_list(src, &limits());
        let mut tokens = Vec::new();
        let first = parse_declaration_list_into(src, &limits(), &mut tokens);
        assert_eq!(first, fresh);
        let longer = ".a { color: rgb(1, 2, 3); content: \"x;y\" }";
        let _ = parse_declaration_list_into(longer, &limits(), &mut tokens);
        let again = parse_declaration_list_into(src, &limits(), &mut tokens);
        assert_eq!(again, fresh);
        let short = parse_declaration_list_into("a: b(1)", &limits(), &mut tokens);
        assert_eq!(short.len(), 1);
        assert_eq!(short[0].value_span.slice("a: b(1)"), "b(1)");
    }

    #[test]
    fn filters_at_rule_blocks_without_parsing_interior() {
        let src = "@media print { .a { color: red; } } @media screen { .b { color: blue; } }";
        let mut keep = |name: &str, prelude: &str| {
            !name.eq_ignore_ascii_case("@media") || !prelude.contains("print")
        };
        let sheet = parse_stylesheet_filtered(src, &limits(), &mut keep);
        assert_eq!(sheet.rules.len(), 2);
        let Rule::At(skipped) = &sheet.rules[0] else {
            panic!("expected at-rule")
        };
        assert!(skipped.nested_rules.is_empty());
        assert!(skipped.block_span.is_some());
        let Rule::At(kept) = &sheet.rules[1] else {
            panic!("expected at-rule")
        };
        assert_eq!(kept.nested_rules.len(), 1);
        assert_eq!(sheet.decls.len(), 1);
        let full = parse_stylesheet(src, &limits());
        assert_eq!(full.decls.len(), 2);
    }

    #[test]
    fn adversarial_nesting_and_parens_do_not_overflow() {
        let limits = StyleLimits {
            max_nesting_depth: 16,
            ..StyleLimits::default()
        };
        let braces = parse_stylesheet(&"{".repeat(10_000), &limits);
        assert!(braces.rules.is_empty());
        let nested = parse_stylesheet(&".a{".repeat(10_000), &limits);
        assert!(!nested.rules.is_empty());
        let parens = parse_stylesheet(&"(".repeat(10_000), &limits);
        assert!(parens.rules.is_empty());
        let decls = parse_declaration_list(&"(".repeat(10_000), &limits);
        assert!(decls.is_empty());
    }
}
