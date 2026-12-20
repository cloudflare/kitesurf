// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Arrow function cover grammar and speculative parameter parsing.

use super::super::ast::{ExprId, ExprKind, FunctionAst, Range};
use super::super::lexer::{Punct, TokenKind};
use super::super::pattern::FormalParams;
use super::super::{Parser, SavedContext, ScopeEnter};
use crate::error::{JsError, Span};

impl Parser<'_> {
    pub(crate) fn try_parse_arrow(&mut self) -> Result<Option<ExprId>, JsError> {
        let single = if self.at_ident() {
            self.try_single_ident_arrow()?
        } else {
            None
        };
        if single.is_some() {
            return Ok(single);
        }
        let async_arrow = if self.at_contextual("async") {
            self.try_async_arrow()?
        } else {
            None
        };
        if async_arrow.is_some() {
            return Ok(async_arrow);
        }
        if self.at_punct(Punct::LParen) {
            return self.try_paren_arrow();
        }
        Ok(None)
    }

    fn try_single_ident_arrow(&mut self) -> Result<Option<ExprId>, JsError> {
        let next = self.peek()?;
        if !matches!(next.kind, TokenKind::Punct(Punct::Arrow)) || next.line_terminator_before {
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
        let expr = self.finish_arrow(start, false, params, saved)?;
        Ok(Some(expr))
    }

    fn try_async_arrow(&mut self) -> Result<Option<ExprId>, JsError> {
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

    fn try_async_paren_arrow(&mut self) -> Result<Option<ExprId>, JsError> {
        let cp = self.checkpoint();
        let start = self.cur.span.start;
        self.bump()?;
        let saved = self.enter_arrow_scope(true);
        let Ok(params) = self.parse_formal_parameters() else {
            self.restore_checkpoint(cp);
            return Ok(None);
        };
        if !self.at_arrow_token() {
            self.restore_checkpoint(cp);
            return Ok(None);
        }
        Ok(Some(self.finish_arrow(start, true, params, saved)?))
    }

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
        let pat = self.arena.pat_ident(atom, span);
        let range_pat = [pat];
        let params = FormalParams {
            range: self.arena.append_pats(&range_pat),
            names: smallvec::smallvec![(atom, span)],
            simple: true,
            span,
        };
        Ok(Some(self.finish_arrow(start, true, params, saved)?))
    }

    fn try_paren_arrow(&mut self) -> Result<Option<ExprId>, JsError> {
        let cp = self.checkpoint();
        let start = self.cur.span.start;
        let saved = self.enter_arrow_scope(false);
        let Ok(params) = self.parse_formal_parameters() else {
            self.restore_checkpoint(cp);
            return Ok(None);
        };
        if !self.at_arrow_token() {
            self.restore_checkpoint(cp);
            return Ok(None);
        }
        Ok(Some(self.finish_arrow(start, false, params, saved)?))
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

    fn finish_arrow(
        &mut self,
        start: u32,
        is_async: bool,
        params: FormalParams,
        saved: SavedContext,
    ) -> Result<ExprId, JsError> {
        self.bump()?;
        self.enter_arrow_body_context(is_async);
        let (body_range, expr_body, body_end, had_use_strict) = self.parse_arrow_body()?;
        let final_strict = self.strict;
        self.validate_params(&params, final_strict, true, had_use_strict)?;
        self.restore_scope(saved);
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
            span,
        });
        Ok(self.arena.push_expr(ExprKind::Arrow(func), span))
    }

    fn parse_arrow_body(&mut self) -> Result<(Range, ExprId, u32, bool), JsError> {
        if self.at_punct(Punct::LBrace) {
            let (range, had_use_strict, span) = self.parse_function_body_block()?;
            return Ok((range, ExprId::NONE, span.end, had_use_strict));
        }
        let expr = self.parse_assignment_expression()?;
        let end = self.arena.expr(expr).span.end;
        Ok((Range::EMPTY, expr, end, false))
    }
}
