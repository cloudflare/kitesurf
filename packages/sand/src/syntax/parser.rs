// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Stylesheet and declaration-list parser over the byte-level fast scanner.

use super::fast_scan::{
    is_custom_name, is_valid_decl_name, scan_block_has_nested_brace, scan_declaration, scan_ident,
    scan_statement, skip_decl_trivia, skip_opaque, skip_top_level_trivia, skip_trivia,
    starts_custom_name, starts_ident, strip_important_span, trim_span, DeclScan,
};
use super::{AtRule, RawDecl, Rule, Span, StyleRule, Stylesheet};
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
    decls: &'a mut Vec<RawDecl>,
}

fn decl_capacity(src: &str) -> usize {
    (src.len() / 12).min(1024)
}

impl<'a> Ctx<'a> {
    fn new(
        src: &'a str,
        limits: &'a StyleLimits,
        keep_at: &'a mut dyn FnMut(&str, &str) -> bool,
        decls: &'a mut Vec<RawDecl>,
    ) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            limits,
            keep_at,
            decls,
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
    let mut rules = Vec::with_capacity((src.len() / 16).min(512));
    let mut decls = Vec::with_capacity(decl_capacity(src));
    {
        let mut ctx = Ctx::new(src, limits, keep_at, &mut decls);
        ctx.parse_rule_list(&mut rules, 0, src.len(), 0, false);
    }
    Stylesheet { rules, decls }
}

fn parse_declaration_list_impl(src: &str, limits: &StyleLimits, decls: &mut Vec<RawDecl>) {
    decls.clear();
    let mut keep_all = |_: &str, _: &str| true;
    let mut ctx = Ctx::new(src, limits, &mut keep_all, decls);
    ctx.parse_decl_block(0, src.len(), false);
}

pub fn parse_declaration_list(src: &str, limits: &StyleLimits) -> Vec<RawDecl> {
    let mut decls = Vec::with_capacity(decl_capacity(src));
    parse_declaration_list_impl(src, limits, &mut decls);
    decls
}

/// Clear `decls` and append the declarations parsed from `src` to it.
pub fn parse_declaration_list_into(src: &str, limits: &StyleLimits, decls: &mut Vec<RawDecl>) {
    parse_declaration_list_impl(src, limits, decls);
}

#[cfg(test)]
mod tests;
