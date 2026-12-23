// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Left-hand-side expressions: member access, calls, optional chains, `new`.

use smallvec::SmallVec;

use super::super::ast::{ExprId, ExprKind, MemberProp, Range};
use super::super::lexer::{Kw, Punct, TokenKind};
use super::super::Parser;
use crate::parser::PError as JsError;
use crate::error::Span;

impl Parser<'_> {
    pub(crate) fn parse_lhs_expression(&mut self) -> Result<ExprId, JsError> {
        let base = self.parse_primary_expression()?;
        let base_is_super = matches!(self.arena.expr(base).kind, ExprKind::Super);
        let mut expr = base;
        // The compiler enters optional-chain mode from the outer node's flag,
        // so continuations after `?.` must carry it too.
        let mut had_optional = false;
        let mut super_access = !base_is_super;
        loop {
            match self.cur.kind {
                TokenKind::Punct(Punct::Dot) => {
                    self.bump()?;
                    let (property, end) = self.parse_member_property()?;
                    expr = self.make_member(expr, property, false, end);
                    super_access = true;
                }
                TokenKind::Punct(Punct::LBracket) => {
                    self.bump()?;
                    let index = self.with_in_allowed(|p| p.parse_expression())?;
                    let end = self.expect_punct(Punct::RBracket)?.end;
                    expr = self.make_member(expr, MemberProp::Expr(index), false, end);
                    super_access = true;
                }
                TokenKind::Punct(Punct::LParen) => {
                    let is_super_call = matches!(self.arena.expr(expr).kind, ExprKind::Super);
                    if is_super_call && !self.ctx.allow_super_call {
                        return Err(JsError::syntax(
                            "'super' keyword unexpected here",
                            self.cur.span,
                        ));
                    }
                    if is_super_call && self.ctx.in_arrow {
                        self.note_new_target();
                    }
                    let (args, end) = self.parse_call_arguments()?;
                    expr = self.make_call(expr, args, false, end);
                    super_access = true;
                }
                TokenKind::Punct(Punct::QuestionDot) => {
                    if matches!(self.arena.expr(expr).kind, ExprKind::Super) {
                        return Err(JsError::syntax(
                            "Invalid optional chain from super expression",
                            self.cur.span,
                        ));
                    }
                    self.bump()?;
                    had_optional = true;
                    expr = self.parse_optional_continuation(expr)?;
                    super_access = true;
                }
                TokenKind::TemplateNoSub | TokenKind::TemplateHead => {
                    if had_optional {
                        return Err(JsError::syntax(
                            "Invalid tagged template on optional chain",
                            self.cur.span,
                        ));
                    }
                    let (parts, span) = self.parse_template_literal(true)?;
                    let start = self.arena.expr(expr).span.start;
                    let tag = self.method_callee(expr);
                    expr = self.arena.push_expr(
                        ExprKind::TaggedTemplate { tag, parts },
                        Span::new(start, span.end),
                    );
                    super_access = true;
                }
                _ => break,
            }
        }
        if base_is_super && !super_access {
            return Err(JsError::syntax(
                "'super' keyword unexpected here",
                self.arena.expr(expr).span,
            ));
        }
        Ok(expr)
    }

    fn parse_optional_continuation(&mut self, base: ExprId) -> Result<ExprId, JsError> {
        match self.cur.kind {
            TokenKind::Punct(Punct::LParen) => {
                let (args, end) = self.parse_call_arguments()?;
                Ok(self.make_call(base, args, true, end))
            }
            TokenKind::Punct(Punct::LBracket) => {
                self.bump()?;
                let index = self.with_in_allowed(|p| p.parse_expression())?;
                let end = self.expect_punct(Punct::RBracket)?.end;
                Ok(self.make_member(base, MemberProp::Expr(index), true, end))
            }
            TokenKind::Ident { .. } | TokenKind::Keyword(_) | TokenKind::PrivateIdent { .. } => {
                let (property, end) = self.parse_member_property()?;
                Ok(self.make_member(base, property, true, end))
            }
            _ => Err(JsError::syntax(
                "Unexpected token after optional chain",
                self.cur.span,
            )),
        }
    }

    pub(crate) fn parse_member_property(&mut self) -> Result<(MemberProp, u32), JsError> {
        let token = self.cur;
        match token.kind {
            TokenKind::PrivateIdent { has_escape } => {
                self.has_private = true;
                self.check_expressions = true;
                self.bump()?;
                let inner_span = Span::new(token.span.start + 1, token.span.end);
                let atom = if has_escape {
                    self.intern_ident_span(inner_span, true)?
                } else {
                    self.atoms.intern(self.slice(inner_span))
                };
                Ok((MemberProp::Private(atom), token.span.end))
            }
            TokenKind::Ident { has_escape } => {
                self.bump()?;
                let atom = self.intern_ident_span(token.span, has_escape)?;
                Ok((MemberProp::Ident(atom), token.span.end))
            }
            TokenKind::Keyword(_) => {
                self.bump()?;
                let atom = self.atoms.intern(self.slice(token.span));
                Ok((MemberProp::Ident(atom), token.span.end))
            }
            _ => Err(self.unexpected_token(token)),
        }
    }

    fn make_member(
        &mut self,
        object: ExprId,
        property: MemberProp,
        optional: bool,
        end: u32,
    ) -> ExprId {
        let start = self.arena.expr(object).span.start;
        self.arena.push_expr(
            ExprKind::Member {
                object,
                property,
                optional,
            },
            Span::new(start, end),
        )
    }

    /// Drops the parentheses of `(o.m)`, which change nothing for a call, so that the compiler
    /// sees a method call. They stay around an optional chain, because they end it.
    fn method_callee(&self, callee: ExprId) -> ExprId {
        let mut inner = callee;
        while let ExprKind::Paren { inner: next } = self.arena.expr(inner).kind {
            inner = next;
        }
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
        let mut name = callee;
        while let ExprKind::Paren { inner } = self.arena.expr(name).kind {
            name = inner;
        }
        if let ExprKind::Identifier(atom) = self.arena.expr(name).kind
            && self.atom_is(atom, "eval")
        {
            self.has_direct_eval = true;
        }
        if self.mark_immediate_callee(callee) {
            for offset in 0..args.len {
                let arg = self.arena.expr_items(args)[offset as usize];
                self.mark_immediate_callee(arg);
            }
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

    fn parse_new_expression_inner(&mut self) -> Result<ExprId, JsError> {
        let new_tok = self.bump()?;
        if self.at_punct(Punct::Dot) {
            self.bump()?;
            return self.finish_new_target(new_tok.start);
        }
        let callee = self.parse_member_expression_for_new()?;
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
        let meta = self.intern_text("new");
        let property = self.intern_text("target");
        Ok(self
            .arena
            .push_expr(ExprKind::MetaProperty { meta, property }, span))
    }

    /// Makes the enclosing function keep `new.target` for this code. An arrow needs it for
    /// `super()` too, because it can run after the constructor has returned.
    fn note_new_target(&mut self) {
        self.mentions_new_target = true;
        let atom = self.intern_text("new.target");
        self.note_lazy_ref(atom);
    }

    fn parse_member_expression_for_new(&mut self) -> Result<ExprId, JsError> {
        let mut expr = self.parse_primary_expression()?;
        loop {
            match self.cur.kind {
                TokenKind::Punct(Punct::Dot) => {
                    self.bump()?;
                    let (property, end) = self.parse_member_property()?;
                    expr = self.make_member(expr, property, false, end);
                }
                TokenKind::Punct(Punct::LBracket) => {
                    self.bump()?;
                    let index = self.with_in_allowed(|p| p.parse_expression())?;
                    let end = self.expect_punct(Punct::RBracket)?.end;
                    expr = self.make_member(expr, MemberProp::Expr(index), false, end);
                }
                TokenKind::Punct(Punct::QuestionDot) => {
                    return Err(JsError::syntax(
                        "Invalid optional chain from new expression",
                        self.cur.span,
                    ));
                }
                TokenKind::Keyword(Kw::New) => break,
                TokenKind::TemplateNoSub | TokenKind::TemplateHead => {
                    let (parts, tspan) = self.parse_template_literal(true)?;
                    let start = self.arena.expr(expr).span.start;
                    let tag = self.method_callee(expr);
                    expr = self.arena.push_expr(
                        ExprKind::TaggedTemplate { tag, parts },
                        Span::new(start, tspan.end),
                    );
                }
                _ => break,
            }
        }
        Ok(expr)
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
