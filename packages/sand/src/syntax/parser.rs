// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Stylesheet and declaration-list parser over the byte-level fast scanner.

use super::fast_scan::{
    scan_block_has_nested_brace, scan_declaration, scan_ident, scan_statement, skip_opaque,
    skip_trivia, starts_ident, trim_span, unquoted_url_end, DeclScan,
};
use super::{AtRule, RawDecl, Rule, Span, StyleRule, Stylesheet, Token};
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
    DECL_AT_RULES
        .iter()
        .any(|rule| name.eq_ignore_ascii_case(rule))
}

fn decl_from_scan(scan: &DeclScan) -> Option<RawDecl> {
    if scan.bad_bang || scan.name_span.is_empty() {
        return None;
    }
    let value_span = scan.value_span?;
    Some(RawDecl {
        name_span: scan.name_span,
        value_span,
        important: scan.important,
    })
}

/// Strip a trailing important marker from a value and refuse any other top-level bang.
pub(crate) fn strip_important_value<'a>(src: &'a str, limits: &StyleLimits) -> Option<&'a str> {
    if limits.max_tokens == 0 && !src.is_empty() {
        return None;
    }
    let bytes = src.as_bytes();
    let hi = src.len();
    let (mut paren, mut bracket, mut brace) = (0u32, 0u32, 0u32);
    let mut first: Option<usize> = None;
    let mut last: Option<(usize, usize)> = None;
    let mut second: Option<(usize, usize)> = None;
    let mut third: Option<(usize, usize)> = None;
    let mut first_bang: Option<usize> = None;
    let mut i = 0usize;
    while i < hi {
        let b = bytes.get(i).copied().unwrap_or(0);
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = skip_opaque(bytes, i, hi).unwrap_or(hi);
            continue;
        }
        let flat = paren == 0 && bracket == 0 && brace == 0;
        if b == b'!' && flat && first_bang.is_none() {
            first_bang = Some(i);
        }
        let start = i;
        let end;
        match b {
            b'(' => {
                if let Some(url_end) = unquoted_url_end(bytes, i, hi) {
                    end = url_end;
                } else {
                    paren = paren.saturating_add(1);
                    end = i + 1;
                }
            }
            b')' => {
                paren = paren.saturating_sub(1);
                end = i + 1;
            }
            b'[' => {
                bracket = bracket.saturating_add(1);
                end = i + 1;
            }
            b']' => {
                bracket = bracket.saturating_sub(1);
                end = i + 1;
            }
            b'{' => {
                brace = brace.saturating_add(1);
                end = i + 1;
            }
            b'}' => {
                brace = brace.saturating_sub(1);
                end = i + 1;
            }
            b'"' | b'\'' | b'\\' => {
                end = skip_opaque(bytes, i, hi).unwrap_or(i + 1);
            }
            b'/' | b'!' => {
                end = i + 1;
            }
            _ => {
                let mut j = i + 1;
                while j < hi {
                    let c = bytes.get(j).copied().unwrap_or(0);
                    if c.is_ascii_whitespace()
                        || matches!(
                            c,
                            b';' | b'{'
                                | b'}'
                                | b':'
                                | b'('
                                | b')'
                                | b'['
                                | b']'
                                | b'!'
                                | b'"'
                                | b'\''
                                | b'\\'
                                | b'/'
                        )
                    {
                        break;
                    }
                    j += 1;
                }
                end = j;
            }
        }
        i = end;
        if first.is_none() {
            first = Some(start);
        }
        third = second;
        second = last;
        last = Some((start, end));
    }
    let is_important = last.is_some_and(|(lo, hi)| {
        bytes
            .get(lo..hi)
            .is_some_and(|unit| unit.eq_ignore_ascii_case(b"important"))
    });
    let bang = second.filter(|(lo, hi)| *hi == *lo + 1 && bytes.get(*lo) == Some(&b'!'));
    let (bang_pos, value_last) = match bang {
        Some((lo, _)) if is_important => (Some(lo), third),
        _ => (None, last),
    };
    let limit = bang_pos.unwrap_or(hi);
    if first_bang.is_some_and(|bang| bang < limit) {
        return None;
    }
    let first = first?;
    let value_last = value_last?;
    let value = Span::new(first as u32, value_last.1 as u32).slice(src);
    (!value.is_empty()).then_some(value)
}

struct Ctx<'a> {
    src: &'a str,
    bytes: &'a [u8],
    limits: &'a StyleLimits,
    keep_at: &'a mut dyn FnMut(&str, &str) -> bool,
    decls: Vec<RawDecl>,
    emitted: usize,
    truncated: bool,
}

impl<'a> Ctx<'a> {
    fn new(
        src: &'a str,
        limits: &'a StyleLimits,
        keep_at: &'a mut dyn FnMut(&str, &str) -> bool,
    ) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            limits,
            keep_at,
            decls: Vec::with_capacity((src.len() / 8).min(4096)),
            emitted: 0,
            truncated: false,
        }
    }

    fn skip_block_body(&self, pos: usize, hi: usize) -> usize {
        scan_block_has_nested_brace(self.bytes, pos, hi).0
    }

    fn parse_decl_block(&mut self, mut pos: usize, hi: usize, in_block: bool) -> usize {
        loop {
            pos = skip_trivia(self.bytes, pos, hi);
            if pos >= hi {
                return pos;
            }
            if self.bytes[pos] == b'}' {
                if in_block {
                    return pos;
                }
                pos += 1;
                continue;
            }
            if self.emitted >= self.limits.max_tokens {
                self.truncated = true;
                return hi;
            }
            let scan = scan_declaration(self.bytes, pos, hi, false);
            let before = pos;
            if let Some(decl) = decl_from_scan(&scan) {
                self.decls.push(decl);
                self.emitted += 1;
            }
            pos = scan.end;
            if (pos < hi && self.bytes[pos] == b';') || pos == before {
                pos += 1;
            }
        }
    }

    fn parse_rule_list(
        &mut self,
        out: &mut Vec<Rule>,
        mut pos: usize,
        hi: usize,
        depth: u16,
        in_block: bool,
    ) -> usize {
        if depth >= self.limits.max_nesting_depth {
            return if in_block {
                self.skip_block_body(pos, hi)
            } else {
                hi
            };
        }
        loop {
            pos = skip_trivia(self.bytes, pos, hi);
            if pos >= hi {
                return pos;
            }
            if in_block && self.bytes[pos] == b'}' {
                return pos;
            }
            if self.emitted >= self.limits.max_tokens {
                self.truncated = true;
                return hi;
            }
            if self.bytes[pos] == b'@' && starts_ident(self.bytes, pos + 1, hi) {
                pos = self.parse_at_rule(out, pos, hi, depth, false);
            } else {
                pos = self.parse_style_rule(out, pos, hi, depth, in_block);
            }
        }
    }

    fn parse_style_rule(
        &mut self,
        out: &mut Vec<Rule>,
        start: usize,
        hi: usize,
        depth: u16,
        in_block: bool,
    ) -> usize {
        let (term, kind) = scan_statement(self.bytes, start, hi, in_block);
        if kind != b'{' {
            return if kind == b';' { term + 1 } else { term };
        }
        let selector = trim_span(self.bytes, start, term);
        let body_start = term + 1;
        if selector.is_empty() {
            let close = self.skip_block_body(body_start, hi);
            return if close < hi && self.bytes[close] == b'}' {
                close + 1
            } else {
                close
            };
        }
        let mut own_decls = Vec::new();
        let mut nested = Vec::new();
        let close = self.parse_style_body(
            &mut nested,
            Some(&mut own_decls),
            body_start,
            hi,
            depth.saturating_add(1),
        );
        let next = if close < hi && self.bytes[close] == b'}' {
            close + 1
        } else {
            close
        };
        let decl_start = self.decls.len() as u32;
        let decl_len = own_decls.len() as u32;
        self.decls.extend_from_slice(&own_decls);
        out.push(Rule::Style(StyleRule {
            selector_span: selector,
            decl_start,
            decl_len,
            nested_rules: nested,
        }));
        self.emitted += 1;
        next
    }

    fn parse_style_body(
        &mut self,
        out: &mut Vec<Rule>,
        mut own_decls: Option<&mut Vec<RawDecl>>,
        mut pos: usize,
        hi: usize,
        depth: u16,
    ) -> usize {
        if depth >= self.limits.max_nesting_depth {
            return self.skip_block_body(pos, hi);
        }
        let mut before_nested = own_decls.is_some();
        loop {
            pos = skip_trivia(self.bytes, pos, hi);
            if pos >= hi {
                return pos;
            }
            if self.bytes[pos] == b'}' {
                return pos;
            }
            if self.emitted >= self.limits.max_tokens {
                self.truncated = true;
                return hi;
            }
            if self.bytes[pos] == b'@' && starts_ident(self.bytes, pos + 1, hi) {
                before_nested = false;
                pos = self.parse_at_rule(out, pos, hi, depth, true);
                continue;
            }
            let custom = self.bytes[pos] == b'-' && self.bytes.get(pos + 1) == Some(&b'-');
            let scan = scan_declaration(self.bytes, pos, hi, !custom);
            if scan.has_block {
                before_nested = false;
                pos = self.parse_style_rule(out, pos, hi, depth, true);
                continue;
            }
            let before = pos;
            let decl = decl_from_scan(&scan);
            pos = scan.end;
            if (pos < hi && self.bytes[pos] == b';') || pos == before {
                pos += 1;
            }
            if before_nested && own_decls.is_some() {
                if let Some(decl) = decl {
                    if let Some(target) = own_decls.as_deref_mut() {
                        target.push(decl);
                    }
                    self.emitted += 1;
                }
            } else {
                let decl_start = self.decls.len() as u32;
                if let Some(decl) = decl {
                    self.decls.push(decl);
                    self.emitted += 1;
                }
                let decl_len = self.decls.len() as u32 - decl_start;
                if decl_len > 0 {
                    out.push(Rule::Style(StyleRule {
                        selector_span: Span::new(before as u32, before as u32),
                        decl_start,
                        decl_len,
                        nested_rules: Vec::new(),
                    }));
                    self.emitted += 1;
                }
            }
        }
    }

    fn parse_at_rule(
        &mut self,
        out: &mut Vec<Rule>,
        start: usize,
        hi: usize,
        depth: u16,
        in_style: bool,
    ) -> usize {
        let src = self.src;
        let name_end = scan_ident(self.bytes, start + 1, hi);
        let name_span = Span::new(start as u32, name_end as u32);
        let (term, kind) = scan_statement(self.bytes, name_end, hi, true);
        let mut prelude_start = name_end;
        while prelude_start < term
            && self.bytes[prelude_start] == b'/'
            && self.bytes.get(prelude_start + 1) == Some(&b'*')
        {
            match skip_opaque(self.bytes, prelude_start, term) {
                Some(next) => prelude_start = next,
                None => break,
            }
        }
        let trimmed = trim_span(self.bytes, name_end, term);
        let empty = prelude_start >= term || skip_trivia(self.bytes, prelude_start, term) >= term;
        let prelude = if empty {
            Span::new(prelude_start as u32, prelude_start as u32)
        } else {
            Span::new(prelude_start as u32, trimmed.end)
        };
        if kind != b'{' {
            out.push(Rule::At(AtRule {
                name_span,
                prelude_span: prelude,
                block_span: None,
                nested_rules: Vec::new(),
                decl_start: self.decls.len() as u32,
                decl_len: 0,
            }));
            self.emitted += 1;
            return if kind == b';' { term + 1 } else { term };
        }
        let lbrace = term;
        let body_start = term + 1;
        let name = name_span.slice(src);
        let prelude_text = prelude.slice(src);
        let decl_start = self.decls.len() as u32;
        let mut nested = Vec::new();
        let close = if (self.keep_at)(name, prelude_text) {
            let child_depth = depth.saturating_add(1);
            if is_decl_at_rule(name) {
                if child_depth >= self.limits.max_nesting_depth {
                    self.skip_block_body(body_start, hi)
                } else {
                    self.parse_decl_block(body_start, hi, true)
                }
            } else if in_style {
                self.parse_style_body(&mut nested, None, body_start, hi, child_depth)
            } else {
                self.parse_rule_list(&mut nested, body_start, hi, child_depth, true)
            }
        } else {
            self.skip_block_body(body_start, hi)
        };
        let closed = close < hi && self.bytes[close] == b'}';
        let close_end = if closed { close + 1 } else { lbrace + 1 };
        let decl_len = (self.decls.len() as u32).saturating_sub(decl_start);
        out.push(Rule::At(AtRule {
            name_span,
            prelude_span: prelude,
            block_span: Some(Span::new(lbrace as u32, close_end as u32)),
            nested_rules: nested,
            decl_start,
            decl_len,
        }));
        self.emitted += 1;
        if closed {
            close + 1
        } else {
            close
        }
    }
}

pub fn parse_stylesheet(src: &str, limits: &StyleLimits) -> Stylesheet {
    parse_stylesheet_filtered(src, limits, &mut |_: &str, _: &str| true)
}

pub fn parse_stylesheet_filtered(
    src: &str,
    limits: &StyleLimits,
    keep_at: &mut dyn FnMut(&str, &str) -> bool,
) -> Stylesheet {
    let mut ctx = Ctx::new(src, limits, keep_at);
    let mut rules = Vec::with_capacity((src.len() / 16).min(1024));
    ctx.parse_rule_list(&mut rules, 0, src.len(), 0, false);
    Stylesheet {
        rules,
        decls: ctx.decls,
        truncated: ctx.truncated,
    }
}

fn parse_declaration_list_impl(src: &str, limits: &StyleLimits) -> Vec<RawDecl> {
    let mut keep_all = |_: &str, _: &str| true;
    let mut ctx = Ctx::new(src, limits, &mut keep_all);
    ctx.parse_decl_block(0, src.len(), false);
    ctx.decls
}

pub fn parse_declaration_list(src: &str, limits: &StyleLimits) -> Vec<RawDecl> {
    parse_declaration_list_impl(src, limits)
}

/// Same as parse_declaration_list; the token buffer parameter is retained for callers.
pub fn parse_declaration_list_into(
    src: &str,
    limits: &StyleLimits,
    _tokens: &mut Vec<Token>,
) -> Vec<RawDecl> {
    parse_declaration_list_impl(src, limits)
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
