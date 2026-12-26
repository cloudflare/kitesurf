// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Arrow function cover grammar and speculative parameter parsing.

use super::super::ast::{ExprId, ExprKind, FunctionKind, Range};
use super::super::lexer::{Punct, TokenKind};
use super::super::pattern::FormalParams;
use super::super::stmt::FunctionSpec;
use super::super::{Parser, SavedContext, ScopeEnter};
use crate::atom::Atom;
use crate::parser::PError as JsError;
use crate::error::Span;

#[optimize(size)]
fn skip_simple_string(bytes: &[u8], mut pos: usize, quote: u8) -> Option<usize> {
    while let Some(&b) = bytes.get(pos) {
        if b == quote {
            return Some(pos + 1);
        }
        if b == b'\\' || b == b'\n' || b == b'\r' || b >= 0x80 {
            return None;
        }
        pos += 1;
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ParenArrow {
    No,
    Maybe,
    Definite,
}

enum CommentAfterParen {
    Done(usize),
    No,
    Maybe,
}

#[optimize(size)]
fn skip_after_paren_comment(bytes: &[u8], pos: usize) -> CommentAfterParen {
    match bytes.get(pos + 1) {
        Some(&b'/') => CommentAfterParen::No,
        Some(&b'*') => {
            let mut i = pos + 2;
            while let Some(&c) = bytes.get(i) {
                if c == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    return CommentAfterParen::Done(i + 2);
                }
                if c == b'\n' || c == b'\r' {
                    return CommentAfterParen::No;
                }
                if c >= 0x80 {
                    return CommentAfterParen::Maybe;
                }
                i += 1;
            }
            CommentAfterParen::No
        }
        _ => CommentAfterParen::No,
    }
}

#[optimize(size)]
fn after_paren_arrow_possible(bytes: &[u8], mut pos: usize) -> ParenArrow {
    while let Some(&w) = bytes.get(pos) {
        match w {
            b' ' | b'\t' | 0x0B | 0x0C => pos += 1,
            b'\n' | b'\r' => return ParenArrow::No,
            b'=' => {
                return if bytes.get(pos + 1) == Some(&b'>') {
                    ParenArrow::Definite
                } else {
                    ParenArrow::No
                };
            }
            b'/' => match skip_after_paren_comment(bytes, pos) {
                CommentAfterParen::Done(next) => pos = next,
                CommentAfterParen::No => return ParenArrow::No,
                CommentAfterParen::Maybe => return ParenArrow::Maybe,
            },
            b'\\' => return ParenArrow::Maybe,
            b'"' | b'\'' | b'`' | b'#' => return ParenArrow::No,
            w if w >= 0x80 => return ParenArrow::Maybe,
            _ => return ParenArrow::No,
        }
    }
    ParenArrow::No
}

const fn paren_scan_lut() -> [u8; 256] {
    let mut table = [0u8; 256];
    table[b'(' as usize] = 1;
    table[b')' as usize] = 2;
    table[b'"' as usize] = 3;
    table[b'\'' as usize] = 4;
    let mut i = 128usize;
    while i < 256 {
        table[i] = 5;
        i += 1;
    }
    table[b'`' as usize] = 5;
    table[b'/' as usize] = 5;
    table[b'\\' as usize] = 5;
    table[b'#' as usize] = 5;
    table[b'=' as usize] = 6;
    table
}

static PAREN_SCAN: [u8; 256] = paren_scan_lut();

const PAREN_ARROW_RESERVED: [&[u8]; 11] = [
    b"function",
    b"class",
    b"new",
    b"this",
    b"typeof",
    b"void",
    b"delete",
    b"true",
    b"false",
    b"null",
    b"super",
];

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b == b'\\'
}

#[optimize(size)]
fn cannot_start_paren_arrow(bytes: &[u8], open: usize) -> bool {
    let mut pos = open + 1;
    while matches!(
        bytes.get(pos),
        Some(b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C)
    ) {
        pos += 1;
    }
    let Some(&first) = bytes.get(pos) else {
        return false;
    };
    if matches!(
        first,
        b'(' | b'0'..=b'9' | b'"' | b'\'' | b'`' | b'!' | b'~' | b'+' | b'-'
    ) {
        return true;
    }
    if !matches!(first, b'f' | b'c' | b'n' | b't' | b'v' | b'd' | b's') {
        return false;
    }
    let rest = &bytes[pos..];
    for word in PAREN_ARROW_RESERVED {
        if rest.starts_with(word) {
            return match rest.get(word.len()) {
                None => true,
                Some(&next) => next < 0x80 && !is_ident_continue(next),
            };
        }
    }
    false
}

// A clean scan to the matching `)` with no `=>` inside proves nested opens are not arrows,
// so record the range and answer later opens inside it in O(1).
#[optimize(size)]
fn paren_arrow_scan(bytes: &[u8], open: u32, no_arrow: &mut (u32, u32)) -> ParenArrow {
    if no_arrow.0 <= open && open < no_arrow.1 {
        return ParenArrow::No;
    }
    if cannot_start_paren_arrow(bytes, open as usize) {
        return ParenArrow::No;
    }
    let mut depth = 0u32;
    let mut pos = open as usize;
    let mut saw_arrow = false;
    while let Some(&b) = bytes.get(pos) {
        match PAREN_SCAN[b as usize] {
            0 => pos += 1,
            1 => {
                depth += 1;
                pos += 1;
            }
            2 => {
                depth = depth.saturating_sub(1);
                if depth != 0 {
                    pos += 1;
                    continue;
                }
                let res = after_paren_arrow_possible(bytes, pos + 1);
                if res == ParenArrow::No && !saw_arrow {
                    *no_arrow = (open, pos as u32);
                }
                return res;
            }
            3 | 4 => match skip_simple_string(bytes, pos + 1, b) {
                Some(next) => pos = next,
                None => return ParenArrow::Maybe,
            },
            6 => {
                if bytes.get(pos + 1) == Some(&b'>') {
                    saw_arrow = true;
                }
                pos += 1;
            }
            _ => return ParenArrow::Maybe,
        }
    }
    ParenArrow::No
}

#[cfg(test)]
fn paren_arrow_possible(bytes: &[u8], open: u32, no_arrow: &mut (u32, u32)) -> bool {
    paren_arrow_scan(bytes, open, no_arrow) != ParenArrow::No
}

#[optimize(size)]
pub(crate) fn after_ident_arrow_possible(bytes: &[u8], mut pos: usize) -> Option<bool> {
    loop {
        let Some(&b) = bytes.get(pos) else {
            return Some(false);
        };
        match b {
            b' ' | b'\t' | 0x0B | 0x0C => pos += 1,
            b'\n' | b'\r' => return Some(false),
            b'=' => return Some(bytes.get(pos + 1) == Some(&b'>')),
            b'/' => return None,
            b if b >= 0x80 => return None,
            _ => return Some(false),
        }
    }
}

impl Parser<'_> {
    pub(crate) fn try_parse_arrow(&mut self) -> Result<Option<ExprId>, JsError> {
        if self.at_ident() {
            if let Some(arrow) = self.try_single_ident_arrow()? {
                return Ok(Some(arrow));
            }
            if self.at_async_keyword() {
                return self.try_async_arrow();
            }
            return Ok(None);
        }
        if self.at_punct(Punct::LParen) {
            return self.try_paren_arrow(false);
        }
        Ok(None)
    }

    /// The parameters of an arrow whose parameter list is one identifier.
    fn single_param(&mut self, atom: Atom, span: Span) -> FormalParams {
        let pat = self.arena.pat_ident(atom, span);
        FormalParams {
            range: self.arena.append_pats(&[pat]),
            names: smallvec::smallvec![(atom, span)],
            simple: true,
            span,
        }
    }

    fn try_single_ident_arrow(&mut self) -> Result<Option<ExprId>, JsError> {
        let arrow_ahead =
            match after_ident_arrow_possible(self.source.as_bytes(), self.cur.span.end as usize) {
                Some(ahead) => ahead,
                None => {
                    let next = self.peek()?;
                    matches!(next.kind, Punct::Arrow) && !next.line_terminator_before
                }
            };
        if !arrow_ahead {
            return Ok(None);
        }
        let start = self.cur.span.start;
        let saved = self.enter_arrow_scope(false);
        let (atom, span) = self.parse_binding_identifier(false)?;
        let params = self.single_param(atom, span);
        Ok(Some(self.finish_arrow(start, false, params, saved)?))
    }

    #[optimize(size)]
    fn try_async_arrow(&mut self) -> Result<Option<ExprId>, JsError> {
        let next = self.peek()?;
        if next.line_terminator_before {
            return Ok(None);
        }
        match next.kind {
            Punct::LParen => self.try_paren_arrow(true),
            TokenKind::Ident | TokenKind::IdentEsc => self.try_async_ident_arrow(),
            _ => Ok(None),
        }
    }

    /// Identifies one attempt to read `(` as arrow parameters. The context is part of the key,
    /// because `yield`, `await` and strict mode change which parameters are valid.
    fn arrow_attempt_key(&self, is_async: bool) -> u64 {
        let mut high = 0u64;
        for flag in [
            is_async,
            self.strict,
            self.ctx.in_function,
            self.ctx.class_init,
            self.ctx.in_generator,
            self.ctx.allow_await,
            self.ctx.await_reserved,
            self.ctx.yield_reserved,
            self.ctx.allow_super,
            self.ctx.allow_super_call,
            self.ctx.allow_return,
            self.is_module,
            self.module_top_level,
            self.allow_in,
        ] {
            high = (high << 1) | u64::from(flag);
        }
        (high << 32) | u64::from(self.cur.span.start)
    }

    #[optimize(size)]
    fn try_async_ident_arrow(&mut self) -> Result<Option<ExprId>, JsError> {
        let cp = self.checkpoint();
        let start = self.cur.span.start;
        self.bump()?;
        let saved = self.enter_arrow_scope(true);
        let Ok((atom, span)) = self.parse_binding_identifier(false) else {
            self.restore_checkpoint(cp);
            return Ok(None);
        };
        if !self.at_arrow_token() {
            self.restore_checkpoint(cp);
            return Ok(None);
        }
        let params = self.single_param(atom, span);
        Ok(Some(self.finish_arrow(start, true, params, saved)?))
    }

    /// Speculatively reads `(` as the parameter list of an arrow, skipping `async` first
    /// when the arrow is async.
    #[optimize(size)]
    fn try_paren_arrow(&mut self, is_async: bool) -> Result<Option<ExprId>, JsError> {
        if !is_async {
            match paren_arrow_scan(
                self.source.as_bytes(),
                self.cur.span.start,
                &mut self.no_arrow_range,
            ) {
                ParenArrow::No => return Ok(None),
                ParenArrow::Definite => {
                    let start = self.cur.span.start;
                    let saved = self.enter_arrow_scope(false);
                    let params = self.parse_formal_parameters()?;
                    if !self.at_arrow_token() {
                        return Err(JsError::syntax("Expected '=>'", self.cur.span));
                    }
                    return Ok(Some(self.finish_arrow(start, false, params, saved)?));
                }
                ParenArrow::Maybe => {}
            }
        }
        let key = if self.failed_arrows.is_empty() {
            None
        } else {
            let key = self.arrow_attempt_key(is_async);
            if self.failed_arrows.contains(&key) {
                return Ok(None);
            }
            Some(key)
        };
        let cp = self.checkpoint();
        let start = self.cur.span.start;
        if is_async {
            self.bump()?;
        }
        let saved = self.enter_arrow_scope(is_async);
        let Ok(params) = self.parse_formal_parameters() else {
            self.restore_checkpoint(cp);
            let key = key.unwrap_or_else(|| self.arrow_attempt_key(is_async));
            self.failed_arrows.insert(key);
            return Ok(None);
        };
        if !self.at_arrow_token() {
            self.restore_checkpoint(cp);
            let key = key.unwrap_or_else(|| self.arrow_attempt_key(is_async));
            self.failed_arrows.insert(key);
            return Ok(None);
        }
        Ok(Some(self.finish_arrow(start, is_async, params, saved)?))
    }

    fn enter_arrow_scope(&mut self, is_async: bool) -> SavedContext {
        let strict = self.strict;
        self.enter_function_scope(ScopeEnter {
            is_arrow: true,
            ..ScopeEnter::new(strict, is_async, false)
        })
    }

    fn at_arrow_token(&self) -> bool {
        self.at_punct(Punct::Arrow) && !self.cur.line_terminator_before
    }

    #[optimize(size)]
    fn finish_arrow(
        &mut self,
        start: u32,
        is_async: bool,
        params: FormalParams,
        saved: SavedContext,
    ) -> Result<ExprId, JsError> {
        self.bump()?;
        for &(atom, _) in &params.names {
            self.declare_lazy_param_name(atom);
        }
        self.push_lazy_body_scope();
        self.enter_arrow_body_context(is_async);
        self.allow_in = saved.allow_in;
        let (body_range, expr_body, body_end, had_use_strict, preparsed) =
            self.parse_arrow_body(start, is_async, &params)?;
        let final_strict = self.strict;
        self.validate_params(&params, final_strict, true, had_use_strict)?;
        let span = Span::new(start, body_end);
        let func = self.finish_function(
            FunctionSpec {
                name: None,
                params: params.range,
                body: body_range,
                expr_body,
                strict: final_strict,
                is_async,
                is_generator: false,
                kind: FunctionKind::Arrow,
                span,
                lazy_allowed: true,
                preparsed,
                no_refs: false,
            },
            saved,
        );
        Ok(self.arena.push_expr(ExprKind::Arrow(func), span))
    }

    #[optimize(size)]
    fn parse_arrow_body(
        &mut self,
        start: u32,
        _is_async: bool,
        params: &FormalParams,
    ) -> Result<(Range, ExprId, u32, bool, bool), JsError> {
        if self.at_punct(Punct::LBrace) {
            let saved_allow_in = self.allow_in;
            self.allow_in = true;
            let parsed = if self.preparse_min_bytes != 0 {
                self.parse_or_preparse_body(start, params, None, true)
            } else {
                self.parse_function_body_block()
                    .map(|(range, strict, span)| (range, strict, span, false, false))
            };
            self.allow_in = saved_allow_in;
            let (range, had_use_strict, span, preparsed, _) = parsed?;
            return Ok((range, ExprId::NONE, span.end, had_use_strict, preparsed));
        }
        let expr = self.parse_assignment_expression()?;
        let end = self.arena.expr(expr).span.end;
        Ok((Range::EMPTY, expr, end, false, false))
    }
}

#[cfg(test)]
mod tests {
    use super::{ParenArrow, paren_arrow_possible, paren_arrow_scan};

    fn possible_at_opens(source: &[u8]) -> Vec<bool> {
        let mut no_arrow = (0, 0);
        source
            .iter()
            .enumerate()
            .filter(|&(_, b)| *b == b'(')
            .map(|(open, _)| paren_arrow_possible(source, open as u32, &mut no_arrow))
            .collect()
    }

    #[test]
    fn nested_paren_arrow_guard_matches_arrows() {
        assert_eq!(possible_at_opens(b"((((x))))"), vec![false; 4]);
        let mut no_arrow = (0, 0);
        assert!(!paren_arrow_possible(b"(a + (b + (c)))", 0, &mut no_arrow));
        assert_eq!(no_arrow, (0, 14));
        assert_eq!(possible_at_opens(b"(((a) => a))"), vec![false, false, true]);
        let mut no_arrow = (0, 0);
        assert!(!paren_arrow_possible(b"((x)) => 1", 0, &mut no_arrow));
    }

    #[test]
    fn nested_paren_arrow_forms_evaluate() {
        assert_eq!(
            crate::eval_fresh("var x = 7; ((((x))))").expect("nested parens"),
            "7"
        );
        assert_eq!(
            crate::eval_fresh("(((a) => a))(5)").expect("nested arrow"),
            "5"
        );
    }

    #[test]
    fn paren_arrow_rejects_reserved_and_literal_starts_only() {
        let rejected: &[&[u8]] = &[
            b"(function () {})()",
            b"(class {})",
            b"(new Foo())",
            b"(this.x)",
            b"(1 + 2)",
            b"('a')",
            b"(!x)",
            b"(true)",
            b"(null)",
            b"((x)) => 1",
        ];
        for source in rejected {
            let mut no_arrow = (0, 0);
            assert!(
                !paren_arrow_possible(source, 0, &mut no_arrow),
                "{source:?}"
            );
        }
        let accepted: &[&[u8]] = &[
            b"(functionName) => 1",
            b"(new_) => 1",
            b"(true$) => 1",
            b"(function\\u0061) => 1",
            b"(/*c*/ a) => 1",
        ];
        for source in accepted {
            let mut no_arrow = (0, 0);
            assert!(paren_arrow_possible(source, 0, &mut no_arrow), "{source:?}");
        }
        let definite: &[&[u8]] = &[
            b"(x) => x",
            b"({ a, b: [c] = [1] }) => a",
            b"(a, b) => a + b",
        ];
        for source in definite {
            let mut no_arrow = (0, 0);
            assert_eq!(
                paren_arrow_scan(source, 0, &mut no_arrow),
                ParenArrow::Definite,
                "{source:?}"
            );
        }
        let mut no_arrow = (0, 0);
        assert_eq!(
            paren_arrow_scan(b"(/*c*/ x) => x", 0, &mut no_arrow),
            ParenArrow::Maybe
        );
        for source in [&b"(x) // c\n => 1"[..], b"(x) /*\n*/ => 1"] {
            let mut no_arrow = (0, 0);
            assert_eq!(
                paren_arrow_scan(source, 0, &mut no_arrow),
                ParenArrow::No,
                "{source:?}"
            );
        }
        let mut no_arrow = (0, 0);
        assert_eq!(
            paren_arrow_scan(b"(x) /* ok */ => 1", 0, &mut no_arrow),
            ParenArrow::Definite
        );
        let mut no_arrow = (0, 0);
        assert_eq!(
            paren_arrow_scan(b"(x) /* caf\xc3\xa9 */ => 1", 0, &mut no_arrow),
            ParenArrow::Maybe
        );
        for source in [&b"(x + 1)"[..], b"(function () {})()"] {
            let mut no_arrow = (0, 0);
            assert_eq!(
                paren_arrow_scan(source, 0, &mut no_arrow),
                ParenArrow::No,
                "{source:?}"
            );
        }
    }
}
