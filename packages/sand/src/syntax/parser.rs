// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Stylesheet and declaration-list parser over the byte-level fast scanner.

use super::fast_scan::{
    is_custom_name, is_valid_decl_name, scan_block_has_nested_brace, scan_declaration, scan_ident,
    scan_statement, skip_decl_trivia, skip_opaque, skip_top_level_trivia, skip_trivia,
    starts_custom_name, starts_ident, strip_important_span, trim_span, DeclScan,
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

fn decl_from_scan(bytes: &[u8], scan: &DeclScan) -> Option<RawDecl> {
    let (name_lo, name_hi) = (scan.name_span.start as usize, scan.name_span.end as usize);
    // Other names are looked up in a table of valid names, so only custom names are checked.
    let custom = bytes.get(name_lo..name_hi).is_some_and(is_custom_name);
    if scan.bad_bang || (custom && !is_valid_decl_name(bytes, name_lo, name_hi)) {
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
pub(crate) fn strip_important_value<'a>(src: &'a str, _limits: &StyleLimits) -> Option<&'a str> {
    let span = strip_important_span(src.as_bytes())?;
    Some(span.slice(src))
}

struct Ctx<'a> {
    src: &'a str,
    bytes: &'a [u8],
    limits: &'a StyleLimits,
    keep_at: &'a mut dyn FnMut(&str, &str) -> bool,
    decls: Vec<RawDecl>,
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
            decls: Vec::with_capacity((src.len() / 12).min(1024)),
        }
    }

    fn skip_block_body(&self, pos: usize, hi: usize) -> usize {
        scan_block_has_nested_brace(self.bytes, pos, hi).0
    }

    fn parse_decl_block(&mut self, mut pos: usize, hi: usize, in_block: bool) -> usize {
        loop {
            pos = skip_decl_trivia(self.bytes, pos, hi);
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
            let scan = scan_declaration(self.bytes, pos, hi, false);
            let before = pos;
            if let Some(decl) = decl_from_scan(self.bytes, &scan) {
                self.decls.push(decl);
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
            pos = if in_block {
                skip_trivia(self.bytes, pos, hi)
            } else {
                skip_top_level_trivia(self.bytes, pos, hi)
            };
            if pos >= hi {
                return pos;
            }
            if in_block && self.bytes[pos] == b'}' {
                return pos;
            }
            if self.bytes[pos] == b'@' && starts_ident(self.bytes, pos + 1, hi) {
                pos = self.parse_at_rule(out, pos, hi, depth, false);
            } else {
                pos = self.parse_style_rule(out, pos, hi, depth, in_block, false);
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
        nested: bool,
    ) -> usize {
        let (term, kind) = scan_statement(self.bytes, start, hi, in_block, nested);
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
        let decl_start = self.decls.len() as u32;
        let mut own_decls = 0u32;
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
        out.push(Rule::Style(StyleRule {
            selector_span: selector,
            decl_start,
            decl_len: own_decls,
            nested_rules: nested,
        }));
        next
    }

    fn parse_style_body(
        &mut self,
        out: &mut Vec<Rule>,
        mut own_decls: Option<&mut u32>,
        mut pos: usize,
        hi: usize,
        depth: u16,
    ) -> usize {
        if depth >= self.limits.max_nesting_depth {
            return self.skip_block_body(pos, hi);
        }
        let mut before_nested = own_decls.is_some();
        loop {
            pos = skip_decl_trivia(self.bytes, pos, hi);
            if pos >= hi {
                return pos;
            }
            if self.bytes[pos] == b'}' {
                return pos;
            }
            if self.bytes[pos] == b'@' && starts_ident(self.bytes, pos + 1, hi) {
                before_nested = false;
                pos = self.parse_at_rule(out, pos, hi, depth, true);
                continue;
            }
            let custom = starts_custom_name(self.bytes, pos, hi);
            let scan = scan_declaration(self.bytes, pos, hi, !custom);
            if scan.has_block {
                before_nested = false;
                pos = self.parse_style_rule(out, pos, hi, depth, true, true);
                continue;
            }
            let before = pos;
            let decl = decl_from_scan(self.bytes, &scan);
            pos = scan.end;
            if (pos < hi && self.bytes[pos] == b';') || pos == before {
                pos += 1;
            }
            if before_nested && own_decls.is_some() {
                if let Some(decl) = decl {
                    self.decls.push(decl);
                    if let Some(count) = own_decls.as_deref_mut() {
                        *count += 1;
                    }
                }
            } else {
                let decl_start = self.decls.len() as u32;
                if let Some(decl) = decl {
                    self.decls.push(decl);
                }
                let decl_len = self.decls.len() as u32 - decl_start;
                if decl_len > 0 {
                    out.push(Rule::Style(StyleRule {
                        selector_span: Span::new(before as u32, before as u32),
                        decl_start,
                        decl_len,
                        nested_rules: Vec::new(),
                    }));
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
        let (term, kind) = scan_statement(self.bytes, name_end, hi, true, true);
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
            } else if in_style || name.eq_ignore_ascii_case("@scope") {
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
    let mut rules = Vec::with_capacity((src.len() / 16).min(512));
    ctx.parse_rule_list(&mut rules, 0, src.len(), 0, false);
    Stylesheet {
        rules,
        decls: ctx.decls,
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
    fn escaped_important_is_stripped_and_other_bangs_reject() {
        let src = "color: red !\\69 mportant;";
        let decls = parse_declaration_list(src, &limits());
        assert_eq!(decls.len(), 1);
        assert!(decls[0].important);
        assert_eq!(decls[0].value_span.slice(src), "red");
        let imp = |s| strip_important_value(s, &limits());
        assert_eq!(imp("red !\\69 mportant"), Some("red"));
        assert_eq!(imp("!important"), Some(""));
        assert_eq!(imp("red !\\69 mportantx"), None);
        assert!(parse_declaration_list("color: red !\\69 mportantx;", &limits()).is_empty());
    }

    #[test]
    fn dashed_block_starts_rule_and_escaped_custom_keeps_value() {
        let src = ".a { --foo { color: red; } color: green; }";
        let sheet = parse_stylesheet(src, &limits());
        assert!(sheet
            .decls
            .iter()
            .any(|d| d.value_span.slice(src) == "green"));
        assert!(
            matches!(&sheet.rules[0], Rule::Style(o) if matches!(&o.nested_rules[0],
            Rule::Style(n) if n.selector_span.slice(src) == "--foo"))
        );
        let src = ".a { \\2d -x: { a: 1 }; color: green; }";
        let sheet = parse_stylesheet(src, &limits());
        assert_eq!(sheet.decls[0].name_span.slice(src), "\\2d -x");
        let values: Vec<&str> = sheet
            .decls
            .iter()
            .map(|d| d.value_span.slice(src))
            .collect();
        assert_eq!(values, ["{ a: 1 }", "green"]);
        assert!(matches!(&sheet.rules[0], Rule::Style(o) if o.nested_rules.is_empty()));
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

    #[test]
    fn declaration_and_statement_scanners_agree_on_mismatched_groups() {
        let cases: &[&[u8]] = &[b"([);]{}", b"[(];){}", b"[url(a]b);]{}"];
        for unit in cases {
            let decl = scan_declaration(unit, 0, unit.len(), true);
            let (_term, kind) = scan_statement(unit, 0, unit.len(), true, true);
            assert_eq!(decl.has_block, kind == b'{', "unit: {unit:?}");
        }
        let unit = b"([);]{}";
        assert!(!scan_declaration(unit, 0, unit.len(), true).has_block);
        let (_term, kind) = scan_statement(unit, 0, unit.len(), true, true);
        assert_ne!(kind, b'{');
        let normal = b"a{";
        assert!(scan_declaration(normal, 0, normal.len(), true).has_block);
        let (_term, kind) = scan_statement(normal, 0, normal.len(), true, true);
        assert_eq!(kind, b'{');
        let decl_only = b"color: red;";
        assert!(!scan_declaration(decl_only, 0, decl_only.len(), true).has_block);
        let (_term, kind) = scan_statement(decl_only, 0, decl_only.len(), true, true);
        assert_eq!(kind, b';');
    }

    #[test]
    fn rule_lists_over_the_old_rule_cap_are_kept() {
        let limits = StyleLimits::default();
        let css = "a{}".repeat(250_001);
        let sheet = parse_stylesheet(&css, &limits);
        assert_eq!(sheet.rules.len(), 250_001);
        let mut keep = |_: &str, _: &str| true;
        let fast = crate::syntax::scan_stylesheet_fast(&css, &limits, &mut keep);
        assert_eq!(fast.len(), 250_001);
    }

    #[test]
    fn nested_style_body_keeps_every_nested_rule() {
        let limits = StyleLimits::default();
        let css = format!("a{{{}}}", "b{}".repeat(300));
        let sheet = parse_stylesheet(&css, &limits);
        let nested = match sheet.rules.first() {
            Some(Rule::Style(rule)) => rule.nested_rules.len(),
            _ => 0,
        };
        assert_eq!(nested, 300);
    }

    #[test]
    fn cdc_is_skipped_only_at_the_top_level() {
        let src = "--> .a { color: red } .b { -->width: 1px; color: blue }";
        let sheet = parse_stylesheet(src, &limits());
        assert_eq!(sheet.rules.len(), 2);
        let Rule::Style(first) = &sheet.rules[0] else {
            panic!("expected style rule")
        };
        assert_eq!(first.selector_span.slice(src), ".a");
        assert_eq!(sheet.decls.len(), 2);
        let mut keep = |_: &str, _: &str| true;
        let fast = crate::syntax::scan_stylesheet_fast(src, &limits(), &mut keep);
        assert_eq!(fast.len(), 2);
    }

    #[test]
    fn top_level_scope_keeps_bare_declarations_and_nested_rules() {
        let src = "@scope (.card) { color: red; .child { color: blue; } }";
        let sheet = parse_stylesheet(src, &limits());
        let Rule::At(scope) = &sheet.rules[0] else {
            panic!("expected at-rule")
        };
        assert_eq!(scope.nested_rules.len(), 2);
        assert!(
            matches!(&scope.nested_rules[0], Rule::Style(s) if s.selector_span.slice(src).is_empty())
        );
        assert!(
            matches!(&scope.nested_rules[1], Rule::Style(s) if s.selector_span.slice(src) == ".child")
        );
        assert_eq!(sheet.decls.len(), 2);
    }

    #[test]
    fn semicolon_does_not_split_qualified_rule_preludes() {
        let src = "invalid; .evil { display: block !important; }";
        let sheet = parse_stylesheet(src, &limits());
        let Rule::Style(rule) = &sheet.rules[0] else {
            panic!("style")
        };
        assert_eq!(sheet.rules.len(), 1);
        assert_eq!(rule.selector_span.slice(src), "invalid; .evil");
        let media = "@media screen { invalid; .evil { color: red } }";
        let sheet = parse_stylesheet(media, &limits());
        let Rule::At(rule) = &sheet.rules[0] else {
            panic!("at-rule")
        };
        assert_eq!(rule.nested_rules.len(), 1);
        let sheet = parse_stylesheet("@import url(x); .a { color: red }", &limits());
        assert_eq!(sheet.rules.len(), 2);
        assert!(matches!(sheet.rules[0], Rule::At(_)));
    }
}
