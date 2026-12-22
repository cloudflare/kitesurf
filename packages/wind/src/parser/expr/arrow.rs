// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Arrow function cover grammar and speculative parameter parsing.

use super::super::ast::{ExprId, ExprKind, FunctionAst, FunctionKind, Range};
use super::super::lexer::{Punct, TokenKind};
use super::super::pattern::FormalParams;
use super::super::{Parser, SavedContext, ScopeEnter};
use crate::parser::PError as JsError;
use crate::error::Span;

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

fn after_paren_arrow_possible(bytes: &[u8], mut pos: usize) -> bool {
    while let Some(&w) = bytes.get(pos) {
        match w {
            b' ' | b'\t' | 0x0B | 0x0C => pos += 1,
            b'\n' | b'\r' => return false,
            b'=' => return bytes.get(pos + 1) == Some(&b'>'),
            b'/' | b'"' | b'\'' | b'`' | b'\\' | b'#' => return true,
            w if w >= 0x80 => return true,
            _ => return false,
        }
    }
    false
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
    table
}

static PAREN_SCAN: [u8; 256] = paren_scan_lut();

fn paren_arrow_possible(bytes: &[u8], open: usize) -> bool {
    let mut depth = 0u32;
    let mut pos = open;
    while let Some(&b) = bytes.get(pos) {
        match PAREN_SCAN[b as usize] {
            0 => pos += 1,
            1 => {
                depth += 1;
                pos += 1;
            }
            2 => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return after_paren_arrow_possible(bytes, pos + 1);
                }
                pos += 1;
            }
            3 | 4 => match skip_simple_string(bytes, pos + 1, b) {
                Some(next) => pos = next,
                None => return true,
            },
            _ => return true,
        }
    }
    false
}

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

/// An arrow function up to its body.
struct ArrowHead {
    start: u32,
    is_async: bool,
    params: FormalParams,
    saved: SavedContext,
}

impl Parser<'_> {
    /// Not inlined, since other expressions need none of this space. The body is parsed from here,
    /// so all that is only needed to read the parameters stays in `read_arrow_head`.
    #[inline(never)]
    pub(crate) fn try_parse_arrow(&mut self) -> Result<Option<ExprId>, JsError> {
        match self.read_arrow_head()? {
            Some(head) => self.finish_arrow(head).map(Some),
            None => Ok(None),
        }
    }

    #[inline(never)]
    fn read_arrow_head(&mut self) -> Result<Option<ArrowHead>, JsError> {
        if self.at_ident() {
            if let Some(head) = self.try_single_ident_arrow()? {
                return Ok(Some(head));
            }
            let span = self.cur.span;
            if span.end - span.start == 5
                && self.lexer.bytes.get(span.start as usize) == Some(&b'a')
                && self.at_contextual("async")
            {
                return self.try_async_arrow();
            }
            return Ok(None);
        }
        if self.at_punct(Punct::LParen) {
            return self.try_paren_arrow();
        }
        Ok(None)
    }

    fn try_single_ident_arrow(&mut self) -> Result<Option<ArrowHead>, JsError> {
        let arrow_ahead =
            match after_ident_arrow_possible(self.lexer.bytes, self.cur.span.end as usize) {
                Some(ahead) => ahead,
                None => {
                    let next = self.peek()?;
                    matches!(next.kind, TokenKind::Punct(Punct::Arrow))
                        && !next.line_terminator_before
                }
            };
        if !arrow_ahead {
            return Ok(None);
        }
        let start = self.cur.span.start;
        let saved = self.enter_arrow_scope(false);
        let (atom, span) = self.parse_binding_identifier(false)?;
        let pat = self.arena.pat_ident(atom, span);
        let range_pat = [pat];
        let params = FormalParams {
            range: self.arena.append_pats(&range_pat),
            names: smallvec::smallvec![(atom, span)],
            simple: true,
            span,
        };
        Ok(Some(ArrowHead {
            start,
            is_async: false,
            params,
            saved,
        }))
    }

    fn try_async_arrow(&mut self) -> Result<Option<ArrowHead>, JsError> {
        let next = self.peek()?;
        if next.line_terminator_before {
            return Ok(None);
        }
        match next.kind {
            TokenKind::Punct(Punct::LParen) => self.try_async_paren_arrow(),
            TokenKind::Ident { .. } => self.try_async_ident_arrow(),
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

    fn try_async_paren_arrow(&mut self) -> Result<Option<ArrowHead>, JsError> {
        let key = self.arrow_attempt_key(true);
        if self.failed_arrows.contains(&key) {
            return Ok(None);
        }
        let cp = self.checkpoint();
        let start = self.cur.span.start;
        self.bump()?;
        let saved = self.enter_arrow_scope(true);
        let Ok(params) = self.parse_formal_parameters() else {
            self.restore_checkpoint(cp);
            self.failed_arrows.insert(key);
            return Ok(None);
        };
        if !self.at_arrow_token() {
            self.restore_checkpoint(cp);
            self.failed_arrows.insert(key);
            return Ok(None);
        }
        Ok(Some(ArrowHead {
            start,
            is_async: true,
            params,
            saved,
        }))
    }

    fn try_async_ident_arrow(&mut self) -> Result<Option<ArrowHead>, JsError> {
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
        let pat = self.arena.pat_ident(atom, span);
        let range_pat = [pat];
        let params = FormalParams {
            range: self.arena.append_pats(&range_pat),
            names: smallvec::smallvec![(atom, span)],
            simple: true,
            span,
        };
        Ok(Some(ArrowHead {
            start,
            is_async: true,
            params,
            saved,
        }))
    }

    fn try_paren_arrow(&mut self) -> Result<Option<ArrowHead>, JsError> {
        if !paren_arrow_possible(self.lexer.bytes, self.cur.span.start as usize) {
            return Ok(None);
        }
        let key = self.arrow_attempt_key(false);
        if self.failed_arrows.contains(&key) {
            return Ok(None);
        }
        let cp = self.checkpoint();
        let start = self.cur.span.start;
        let saved = self.enter_arrow_scope(false);
        let Ok(params) = self.parse_formal_parameters() else {
            self.restore_checkpoint(cp);
            self.failed_arrows.insert(key);
            return Ok(None);
        };
        if !self.at_arrow_token() {
            self.restore_checkpoint(cp);
            self.failed_arrows.insert(key);
            return Ok(None);
        }
        Ok(Some(ArrowHead {
            start,
            is_async: false,
            params,
            saved,
        }))
    }

    fn enter_arrow_scope(&mut self, is_async: bool) -> SavedContext {
        let strict = self.strict;
        self.enter_function_scope(ScopeEnter {
            strict,
            is_async,
            is_generator: false,
            is_arrow: true,
            allow_super: false,
            allow_super_call: false,
            allow_return: true,
        })
    }

    fn at_arrow_token(&self) -> bool {
        self.at_punct(Punct::Arrow) && !self.cur.line_terminator_before
    }

    fn finish_arrow(&mut self, head: ArrowHead) -> Result<ExprId, JsError> {
        let ArrowHead {
            start,
            is_async,
            params,
            saved,
        } = head;
        self.bump()?;
        self.enter_arrow_body_context(is_async);
        self.allow_in = saved.allow_in;
        let (body_range, expr_body, body_end, had_use_strict) = self.parse_arrow_body()?;
        let final_strict = self.strict;
        self.validate_params(&params, final_strict, true, had_use_strict)?;
        let mentions_arguments = self.mentions_arguments;
        let mentions_new_target = self.mentions_new_target;
        let has_direct_eval = self.has_direct_eval;
        let has_var = self.has_var;
        let lazy = self.function_lazy_bits(true);
        let lazy_refs = self.restore_scope(saved);
        let span = Span::new(start, body_end);
        let func = self.arena.push_function(FunctionAst {
            name: None,
            params: params.range,
            body: body_range,
            expr_body,
            strict: final_strict,
            is_async,
            is_generator: false,
            is_arrow: true,
            kind: FunctionKind::Arrow,
            span,
            mentions_arguments,
            mentions_new_target,
            has_direct_eval,
            has_var,
            lazy,
            lazy_refs,
        });
        Ok(self.arena.push_expr(ExprKind::Arrow(func), span))
    }

    fn parse_arrow_body(&mut self) -> Result<(Range, ExprId, u32, bool), JsError> {
        if self.at_punct(Punct::LBrace) {
            let saved_allow_in = self.allow_in;
            self.allow_in = true;
            let parsed = self.parse_function_body_block();
            self.allow_in = saved_allow_in;
            let (range, had_use_strict, span) = parsed?;
            return Ok((range, ExprId::NONE, span.end, had_use_strict));
        }
        let expr = self.parse_assignment_expression()?;
        let end = self.arena.expr(expr).span.end;
        Ok((Range::EMPTY, expr, end, false))
    }
}
