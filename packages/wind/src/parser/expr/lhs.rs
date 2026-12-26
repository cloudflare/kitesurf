// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Left-hand-side expressions: member access, calls, optional chains, `new`.

use smallvec::SmallVec;

use super::super::ast::{ExprId, ExprKind, MemberProp, Range};
use super::super::lexer::{Punct, Token, TokenKind};
use super::super::Parser;
use crate::atom::Atom;
use crate::error::Span;
use crate::parser::PError as JsError;

impl Parser<'_> {
    pub(crate) fn parse_lhs_expression(&mut self) -> Result<ExprId, JsError> {
        let base = self.parse_primary_expression()?;
        self.parse_member_chain(base, false)
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn syntax(&self, message: &'static str) -> JsError {
        JsError::syntax(message, self.cur.span)
    }

    /// Parses member accesses, calls and tagged templates after a primary expression. A `new`
    /// callee stops at `(` and rejects optional chains.
    fn parse_member_chain(&mut self, base: ExprId, for_new: bool) -> Result<ExprId, JsError> {
        if !Self::continues_member_chain(self.cur.kind, for_new) {
            if !for_new && matches!(self.arena.expr(base).kind, ExprKind::Super) {
                return Err(self.super_unexpected(base));
            }
            return Ok(base);
        }
        let base_is_super = matches!(self.arena.expr(base).kind, ExprKind::Super);
        let mut expr = base;
        // The compiler enters optional-chain mode from the outer node's flag,
        // so continuations after `?.` must carry it too.
        let mut had_optional = false;
        loop {
            match self.cur.kind {
                Punct::Dot => {
                    if let Some(sp) = self
                        .lexer
                        .lex_ascii_prop_then_next(&mut self.cur, &mut self.prev_end)?
                    {
                        let atom = self.intern_plain_ident(sp);
                        expr = self.make_member(expr, MemberProp::Ident(atom), false, sp.end);
                    } else {
                        self.bump()?;
                        let (property, end) = self.parse_member_property()?;
                        expr = self.make_member(expr, property, false, end);
                    }
                }
                Punct::LParen if !for_new => {
                    if base_is_super && expr == base {
                        self.check_super_call()?;
                    }
                    let (args, end) = self.parse_call_arguments()?;
                    expr = self.make_call(expr, args, false, end);
                }
                Punct::LBracket => {
                    expr = self.parse_computed_member(expr, false)?;
                }
                Punct::QuestionDot => {
                    expr = self.parse_optional_chain(expr, for_new)?;
                    had_optional = true;
                }
                TokenKind::TemplateNoSub | TokenKind::TemplateHead => {
                    expr = self.parse_tagged_template(expr, had_optional)?;
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    #[inline]
    fn continues_member_chain(kind: TokenKind, for_new: bool) -> bool {
        match kind {
            Punct::Dot | Punct::LBracket | Punct::QuestionDot => true,
            Punct::LParen => !for_new,
            TokenKind::TemplateNoSub | TokenKind::TemplateHead => true,
            _ => false,
        }
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn check_super_call(&mut self) -> Result<(), JsError> {
        if !self.ctx.allow_super_call {
            return Err(self.syntax("'super' keyword unexpected here"));
        }
        if self.ctx.in_arrow {
            self.note_new_target();
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn super_unexpected(&self, expr: ExprId) -> JsError {
        JsError::syntax(
            "'super' keyword unexpected here",
            self.arena.expr(expr).span,
        )
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn parse_optional_chain(&mut self, expr: ExprId, for_new: bool) -> Result<ExprId, JsError> {
        if for_new {
            return Err(self.syntax("Invalid optional chain from new expression"));
        }
        if matches!(self.arena.expr(expr).kind, ExprKind::Super) {
            return Err(self.syntax("Invalid optional chain from super expression"));
        }
        self.bump()?;
        self.parse_optional_continuation(expr)
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn parse_tagged_template(
        &mut self,
        expr: ExprId,
        had_optional: bool,
    ) -> Result<ExprId, JsError> {
        if had_optional {
            return Err(self.syntax("Invalid tagged template on optional chain"));
        }
        let (parts, span) = self.parse_template_literal(true)?;
        let start = self.arena.expr(expr).span.start;
        let tag = self.method_callee(expr);
        Ok(self.arena.push_expr(
            ExprKind::TaggedTemplate { tag, parts },
            Span::new(start, span.end),
        ))
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn parse_optional_continuation(&mut self, base: ExprId) -> Result<ExprId, JsError> {
        match self.cur.kind {
            Punct::LParen => {
                let (args, end) = self.parse_call_arguments()?;
                Ok(self.make_call(base, args, true, end))
            }
            Punct::LBracket => self.parse_computed_member(base, true),
            TokenKind::PrivateIdent | TokenKind::PrivateIdentEsc => {
                let (property, end) = self.parse_member_property()?;
                Ok(self.make_member(base, property, true, end))
            }
            k if k.is_ident_or_keyword() => {
                let (property, end) = self.parse_member_property()?;
                Ok(self.make_member(base, property, true, end))
            }
            _ => Err(JsError::syntax(
                "Unexpected token after optional chain",
                self.cur.span,
            )),
        }
    }

    fn parse_computed_member(&mut self, base: ExprId, optional: bool) -> Result<ExprId, JsError> {
        self.bump()?;
        let index = self.with_in_allowed(|p| p.parse_expression())?;
        let end = self.expect_punct(Punct::RBracket)?.end;
        Ok(self.make_member(base, MemberProp::Expr(index), optional, end))
    }

    #[inline]
    pub(crate) fn parse_member_property(&mut self) -> Result<(MemberProp, u32), JsError> {
        let token = self.cur;
        match token.kind {
            k @ (TokenKind::Ident | TokenKind::IdentEsc) => {
                let has_escape = k == TokenKind::IdentEsc;
                self.bump()?;
                let atom = self.intern_ident_span(token.span, has_escape)?;
                Ok((MemberProp::Ident(atom), token.span.end))
            }
            k if k.is_keyword() => {
                self.bump()?;
                let atom = self.atoms.intern(self.slice(token.span));
                Ok((MemberProp::Ident(atom), token.span.end))
            }
            k @ (TokenKind::PrivateIdent | TokenKind::PrivateIdentEsc) => {
                let has_escape = k == TokenKind::PrivateIdentEsc;
                self.parse_private_member_property(token, has_escape)
            }
            _ => Err(self.unexpected_token(token)),
        }
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn parse_private_member_property(
        &mut self,
        token: Token,
        has_escape: bool,
    ) -> Result<(MemberProp, u32), JsError> {
        self.has_private = true;
        self.bump()?;
        let atom = self.intern_private_name(token, has_escape)?;
        Ok((MemberProp::Private(atom), token.span.end))
    }

    fn make_member(
        &mut self,
        object: ExprId,
        property: MemberProp,
        optional: bool,
        end: u32,
    ) -> ExprId {
        self.clear_immediate_function(object);
        let start = self.arena.expr(object).span.start;
        let span = Span::new(start, end);
        if let MemberProp::Private(atom) = property {
            self.record_private_use(atom, span);
        }
        self.arena.push_expr(
            ExprKind::Member {
                object,
                property,
                optional,
            },
            span,
        )
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn record_private_use(&mut self, atom: Atom, span: Span) {
        self.private_uses.push((atom, span));
    }

    /// Drops the parentheses of `(o.m)`, which change nothing for a call, so that the compiler
    /// sees a method call. They stay around an optional chain, because they end it.
    fn method_callee(&self, callee: ExprId) -> ExprId {
        let inner = self.unwrap_parens(callee);
        if inner == callee || !matches!(self.arena.expr(inner).kind, ExprKind::Member { .. }) {
            return callee;
        }
        let mut link = inner;
        loop {
            link = match self.arena.expr(link).kind {
                ExprKind::Member { optional: true, .. } | ExprKind::Call { optional: true, .. } => {
                    return callee;
                }
                ExprKind::Member { object, .. } => object,
                ExprKind::Call { callee, .. } => callee,
                _ => return inner,
            };
        }
    }

    fn make_call(&mut self, callee: ExprId, args: Range, optional: bool, end: u32) -> ExprId {
        let name = self.unwrap_parens(callee);
        if let ExprKind::Identifier(atom) = self.arena.expr(name).kind
            && self.atom_is(atom, "eval")
        {
            self.has_direct_eval = true;
        }
        if self.mark_immediate_callee(callee) {
            self.mark_immediate_args(args);
        }
        let start = self.arena.expr(callee).span.start;
        let callee = self.method_callee(callee);
        self.arena.push_expr(
            ExprKind::Call {
                callee,
                args,
                optional,
            },
            Span::new(start, end),
        )
    }

    pub(crate) fn parse_call_arguments(&mut self) -> Result<(Range, u32), JsError> {
        self.expect_punct(Punct::LParen)?;
        let mut args: SmallVec<[ExprId; 8]> = SmallVec::new();
        while !self.at_punct(Punct::RParen) {
            let arg = if self.at_punct(Punct::Ellipsis) {
                let ellipsis = self.bump()?;
                let inner = self.with_in_allowed(|p| p.parse_assignment_expression())?;
                let end = self.arena.expr(inner).span.end;
                self.arena.push_expr(
                    ExprKind::Spread { arg: inner },
                    Span::new(ellipsis.start, end),
                )
            } else {
                self.with_in_allowed(|p| p.parse_assignment_expression())?
            };
            args.push(arg);
            if !self.eat_punct(Punct::Comma)? {
                break;
            }
        }
        if !self.at_punct(Punct::RParen) {
            return Err(JsError::syntax(
                "missing ) after argument list",
                self.cur.span,
            ));
        }
        let end = self.bump()?.end;
        Ok((self.arena.append_exprs(&args), end))
    }

    pub(crate) fn parse_new_expression(&mut self) -> Result<ExprId, JsError> {
        self.push_depth(self.cur.span)?;
        let res = self.parse_new_expression_inner();
        self.pop_depth();
        res
    }

    #[optimize(size)]
    fn parse_new_expression_inner(&mut self) -> Result<ExprId, JsError> {
        let new_tok = self.bump()?;
        if self.at_punct(Punct::Dot) {
            self.bump()?;
            return self.finish_new_target(new_tok.start);
        }
        let base = self.parse_primary_expression()?;
        let callee = self.parse_member_chain(base, true)?;
        self.mark_immediate_callee(callee);
        if matches!(self.arena.expr(callee).kind, ExprKind::Super) {
            return Err(JsError::syntax(
                "'super' keyword unexpected here",
                self.arena.expr(callee).span,
            ));
        }
        let (args, end) = if self.at_punct(Punct::LParen) {
            self.parse_call_arguments()?
        } else {
            (Range::EMPTY, self.arena.expr(callee).span.end)
        };
        Ok(self.arena.push_expr(
            ExprKind::New { callee, args },
            Span::new(new_tok.start, end),
        ))
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn finish_new_target(&mut self, start: u32) -> Result<ExprId, JsError> {
        if !self.at_contextual("target") {
            return Err(self.unexpected());
        }
        let target_tok = self.bump()?;
        let span = Span::new(start, target_tok.end);
        if !self.ctx.in_function {
            return Err(JsError::syntax(
                "new.target expression is not allowed here",
                span,
            ));
        }
        self.note_new_target();
        Ok(self.push_meta("new", "target", span))
    }

    /// Makes the enclosing function keep `new.target` for this code. An arrow needs it for
    /// `super()` too, because it can run after the constructor has returned.
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn note_new_target(&mut self) {
        self.mentions_new_target = true;
        self.note_lazy_special(2);
    }
}

#[cfg(test)]
mod tests {
    use crate::eval_fresh;

    #[test]
    fn chained_optional_access_short_circuits_the_tail() {
        for source in ["null?.x.y", "undefined?.a[0].b()", "null?.().x"] {
            assert_eq!(
                eval_fresh(source).expect("optional chain"),
                "undefined",
                "{source}"
            );
        }
        assert_eq!(
            eval_fresh("({ x: { y: 3 } })?.x.y").expect("optional chain value"),
            "3"
        );
    }

    #[test]
    fn parser_depth_guards_reject_deep_recursion() {
        use crate::error::ErrorKind;
        let new_source = format!("{}Object", "new ".repeat(5000));
        let error = eval_fresh(&new_source).expect_err("new depth");
        assert_eq!(error.kind, ErrorKind::SyntaxError);
        let unary = "!".repeat(5000) + "1";
        let eval_source = format!("(0, eval)({unary:?})");
        let error = eval_fresh(&eval_source).expect_err("unary depth");
        assert_eq!(error.kind, ErrorKind::SyntaxError);
        let parens = format!("{}1{}", "(".repeat(5000), ")".repeat(5000));
        let error = eval_fresh(&parens).expect_err("paren depth");
        assert_eq!(error.kind, ErrorKind::SyntaxError);
        let class_source = format!(
            "var C = {}Object {};",
            "class extends ".repeat(600),
            "{}".repeat(600)
        );
        let error = eval_fresh(&class_source).expect_err("class heritage depth");
        assert_eq!(error.kind, ErrorKind::SyntaxError);
    }
}
