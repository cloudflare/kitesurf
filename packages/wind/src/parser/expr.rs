// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pratt expression parser: assignment, conditional, binary, unary, update.

mod arrow;
mod lhs;
mod object;
mod primary;

pub(crate) use arrow::{ArrowCache, ParenArrow};
#[cfg(test)]
pub(crate) use arrow::{add_arrow_scan_bytes, take_arrow_work};
pub(crate) use object::{MethodModifiers, ParsedKey, is_property_key_start, method_arity};
use super::ast::{AssignOp, BinaryOp, ExprId, ExprKind, LogicalOp, UnaryOp, UpdateOp};
use super::lexer::{Kw, Punct, TokenKind};
use super::Parser;
use crate::parser::PError as JsError;
use crate::error::Span;

#[derive(Clone, Copy)]
enum PrefixOp {
    Unary(UnaryOp, u32),
    Delete(u32),
    Update(UpdateOp, u32),
    Await(u32),
}

/// The prefix operators before one operand. A vector would allocate for the usual one.
type PrefixOps = Vec<PrefixOp>;

impl Parser<'_> {
    /// Brackets lift the `for` head's ban on `in`.
    pub(crate) fn with_in_allowed<T>(
        &mut self,
        parse: impl FnOnce(&mut Self) -> Result<T, JsError>,
    ) -> Result<T, JsError> {
        let result = parse(self);
        self.allow_in = saved;
        result
    }

    /// Parses with `in` banned, as a `for` initializer requires.
    #[inline(always)]
    pub(crate) fn with_in_disallowed<T>(
        &mut self,
        parse: impl FnOnce(&mut Self) -> Result<T, JsError>,
    ) -> Result<T, JsError> {
        let result = parse(self);
        self.allow_in = saved;
        result
    }

    pub(crate) fn parse_expression(&mut self) -> Result<ExprId, JsError> {
        let first = self.parse_assignment_expression()?;
        if !self.at_punct(Punct::Comma) {
            return Ok(first);
        }
        let start = self.arena.expr(first).span.start;
        items.push(first);
        while self.eat_punct(Punct::Comma)? {
            let next = self.parse_assignment_expression()?;
            items.push(next);
        }
        let end = self.arena.expr(*items.last().unwrap_or(&first)).span.end;
        let range = self.arena.append_exprs(&items);
        Ok(self
            .arena
            .push_expr(ExprKind::Sequence { items: range }, Span::new(start, end)))
    }

    pub(crate) fn parse_assignment_expression(&mut self) -> Result<ExprId, JsError> {
        self.push_depth(self.cur.span)?;
        let res = self.parse_assignment_expression_inner();
        self.pop_depth();
        res
    }

    fn try_parse_arrow_or_yield(&mut self) -> Result<Option<ExprId>, JsError> {
        let span = self.cur.span;
            let maybe_arrow = matches!(
                next_byte,
                None | Some(b' ' | b'\t' | b'\n' | b'\r' | b'/' | b'=' | b'\\')
            ) || next_byte.is_some_and(|b| b >= 0x80);
            let potential = maybe_arrow
                    .unwrap_or(true);
            potential || self.at_async_keyword()
        };
        if (ident_candidate || self.at_punct(Punct::LParen))
            && let Some(arrow) = self.try_parse_arrow()?
        {
            return Ok(Some(arrow));
        }
        if self.ctx.in_generator && self.at_contextual("yield") {
            return Ok(Some(self.parse_yield_expression()?));
        }
        Ok(None)
    }

    fn parse_assignment_expression_inner(&mut self) -> Result<ExprId, JsError> {
        if let Some(expr) = self.try_parse_arrow_or_yield()? {
            return Ok(expr);
        }
        let left = self.parse_binary_expression(1, self.allow_in)?;
        let left = if self.at_punct(Punct::Question) {
            self.parse_conditional_chain(left)?
        } else {
            left
        };
        self.finish_assignment(left)
    }

    fn finish_assignment(&mut self, left: ExprId) -> Result<ExprId, JsError> {
        let Some(op) = self.assignment_op() else {
            return Ok(left);
        };
        if op == AssignOp::Assign {
            if matches!(
                self.arena.expr(left).kind,
            ) {
                self.check_destructuring_target(left)?;
            } else {
                self.check_simple_assign_target(left, true)?;
            }
        } else {
            let allow_call = !matches!(op, AssignOp::And | AssignOp::Or | AssignOp::Nullish);
            self.check_simple_assign_target(left, allow_call)?;
        }
        self.bump()?;
        let value = self.parse_assignment_expression()?;
        let start = self.arena.expr(left).span.start;
        let end = self.arena.expr(value).span.end;
        Ok(self.arena.push_expr(
            ExprKind::Assign {
                op,
                target: left,
                value,
            },
            Span::new(start, end),
        ))
    }

    /// Checks a destructuring target, rare next to a plain `a = b`.
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn check_destructuring_target(&mut self, expr: ExprId) -> Result<(), JsError> {
        self.check_assign_target(expr, true, true)
    }

    fn parse_conditional_chain(&mut self, first_test: ExprId) -> Result<ExprId, JsError> {
        let mut test = first_test;
        loop {
            self.bump()?;
            let consequent = self.with_in_allowed(|p| p.parse_assignment_expression())?;
            self.expect_punct(Punct::Colon)?;
            arms.push((test, consequent));
            if let Some(expr) = self.try_parse_arrow_or_yield()? {
                let alternate = self.finish_assignment(expr)?;
                return Ok(self.build_conditional_chain(arms, alternate));
            }
            let next_test = self.parse_binary_expression(1, self.allow_in)?;
            if self.at_punct(Punct::Question) {
                test = next_test;
                continue;
            }
            let alternate = self.finish_assignment(next_test)?;
            return Ok(self.build_conditional_chain(arms, alternate));
        }
    }

        let mut acc = alternate;
        for (test, consequent) in arms.into_iter().rev() {
            let start = self.arena.expr(test).span.start;
            let end = self.arena.expr(acc).span.end;
            acc = self.arena.push_expr(
                ExprKind::Conditional {
                    test,
                    consequent,
                    alternate: acc,
                },
                Span::new(start, end),
            );
        }
        acc
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn parse_yield_expression(&mut self) -> Result<ExprId, JsError> {
        let start_tok = self.bump()?;
        let start = start_tok.start;
        let mut delegate = false;
        let mut arg = ExprId::NONE;
        if !self.cur.line_terminator_before {
            if self.at_punct(Punct::Star) {
                self.bump()?;
                delegate = true;
                arg = self.parse_assignment_expression()?;
            } else if self.token_starts_expression() {
                arg = self.parse_assignment_expression()?;
            }
        }
        let end = if arg.is_none() {
            start_tok.end
        } else {
            self.arena.expr(arg).span.end
        };
        Ok(self
            .arena
            .push_expr(ExprKind::Yield { arg, delegate }, Span::new(start, end)))
    }

    pub(crate) fn parse_binary_expression(
        &mut self,
        min_prec: u8,
        allow_in: bool,
    ) -> Result<ExprId, JsError> {
        let left = self.parse_unary_expression()?;
        let Some(info) = self
            .binary_op(allow_in)
            .filter(|info| info.prec >= min_prec)
        else {
            if self.is_private_name(left) {
                return Err(self.private_name_error(self.arena.expr(left).span));
            }
            return Ok(left);
        };
        self.parse_binary_rest(left, info, min_prec, allow_in)
    }

    #[inline(never)]
    fn parse_binary_rest(
        &mut self,
        mut left: ExprId,
        mut info: BinInfo,
        min_prec: u8,
        allow_in: bool,
    ) -> Result<ExprId, JsError> {
        let mut private_left = self.is_private_name(left);
        loop {
            if private_left && info.kind != BinKind::RelationalIn {
                return Err(self.private_name_error(self.cur.span));
            }
            private_left = false;
            if info.right_assoc {
                left = self.parse_right_assoc_chain(left, info, allow_in)?;
            } else {
                self.bump()?;
                let right = self.parse_binary_expression(info.prec + 1, allow_in)?;
                left = self.combine_binary(left, info, right)?;
            }
            match self.binary_op(allow_in) {
                Some(next) if next.prec >= min_prec => info = next,
                _ => return Ok(left),
            }
        }
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn private_name_error(&self, span: Span) -> JsError {
        JsError::syntax("Unexpected private identifier", span)
    }

    /// Collects and folds a chain of right-associative `**` operators.
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn parse_right_assoc_chain(
        &mut self,
        first: ExprId,
        info: BinInfo,
        allow_in: bool,
    ) -> Result<ExprId, JsError> {
        operands.push(first);
        loop {
            self.bump()?;
            let right = self.parse_unary_expression()?;
            if self.is_private_name(right) {
                return Err(self.private_name_error(self.arena.expr(right).span));
            }
            operands.push(right);
            let Some(next) = self.binary_op(allow_in) else {
                break;
            };
            if next.prec != info.prec {
                break;
            }
        }
        let mut acc = operands.pop().unwrap_or(first);
        while let Some(left_operand) = operands.pop() {
            acc = self.combine_binary(left_operand, info, acc)?;
        }
        Ok(acc)
    }

    fn is_private_name(&self, id: ExprId) -> bool {
        matches!(self.arena.expr(id).kind, ExprKind::PrivateName(_))
    }

    fn combine_binary(
        &mut self,
        left: ExprId,
        info: BinInfo,
        right: ExprId,
    ) -> Result<ExprId, JsError> {
        if info.kind == BinKind::Binary(BinaryOp::Exp)
            && matches!(
                self.arena.expr(left).kind,
                ExprKind::Unary { .. } | ExprKind::Await { .. }
            )
        {
            return Err(self.unary_exponent_error(left));
        }
        let start = self.arena.expr(left).span.start;
        let end = self.arena.expr(right).span.end;
        match info.kind {
            BinKind::Logical(op) => {
                self.check_nullish_mix(op, left, right)?;
                Ok(self
                    .arena
                    .push_expr(ExprKind::Logical { op, left, right }, Span::new(start, end)))
            }
            BinKind::Binary(op) => Ok(self
                .arena
                .push_expr(ExprKind::Binary { op, left, right }, Span::new(start, end))),
            BinKind::RelationalIn => Ok(self.arena.push_expr(
                ExprKind::Binary {
                    op: BinaryOp::In,
                    left,
                    right,
                },
                Span::new(start, end),
            )),
        }
    }

    fn check_nullish_mix(&self, op: LogicalOp, left: ExprId, right: ExprId) -> Result<(), JsError> {
        let nullish = op == LogicalOp::Nullish;
        for id in [left, right] {
            if let ExprKind::Logical { op: inner, .. } = &self.arena.expr(id).kind
                && (*inner == LogicalOp::Nullish) != nullish
            {
                return Err(self.nullish_mix_error(id));
            }
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn unary_exponent_error(&self, left: ExprId) -> JsError {
        JsError::syntax(
            "Unary operator used immediately before exponentiation expression. Parenthesis must be used to disambiguate operator precedence",
            self.arena.expr(left).span,
        )
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn nullish_mix_error(&self, id: ExprId) -> JsError {
        JsError::syntax(
            "Cannot mix '??' with '&&' or '||' without parentheses",
            self.arena.expr(id).span,
        )
    }

    pub(crate) fn parse_unary_expression(&mut self) -> Result<ExprId, JsError> {
        self.push_depth(self.cur.span)?;
        let res = if self.prefix_op().is_some() {
            self.parse_unary_expression_inner()
        } else {
            self.parse_update_expression()
        };
        self.pop_depth();
        res
    }

    fn parse_update_expression(&mut self) -> Result<ExprId, JsError> {
        let mut expr = self.parse_lhs_expression()?;
        if !self.cur.line_terminator_before
            && let Some(op) = self.update_op()
        {
            expr = self.finish_postfix_update(expr, op)?;
        }
        Ok(expr)
    }

    fn update_op(&self) -> Option<UpdateOp> {
        match self.cur.kind {
            _ => None,
        }
    }

    /// Parses an operand with one or more prefix operators, outermost first.
    #[inline(never)]
    fn parse_unary_expression_inner(&mut self) -> Result<ExprId, JsError> {
        let mut ops: PrefixOps = Vec::new();
        while let Some(op) = self.prefix_op() {
            self.bump()?;
            ops.push(op);
        }
        let expr = self.parse_update_expression()?;
        self.apply_prefix_ops(&ops, expr)
    }

    fn prefix_op(&self) -> Option<PrefixOp> {
        let start = self.cur.span.start;
        let op = match self.cur.kind {
            _ if self.ctx.allow_await && self.at_contextual("await") => PrefixOp::Await(start),
            _ => return None,
        };
        Some(op)
    }

    /// Wraps `expr` in its prefix operators, innermost first.
    #[inline(never)]
    fn apply_prefix_ops(&mut self, ops: &PrefixOps, mut expr: ExprId) -> Result<ExprId, JsError> {
        for op in ops.iter().rev() {
            let end = self.arena.expr(expr).span.end;
            expr = match *op {
                PrefixOp::Unary(op, start) => self
                    .arena
                    .push_expr(ExprKind::Unary { op, arg: expr }, Span::new(start, end)),
                PrefixOp::Delete(start) => {
                    self.check_delete_target(expr)?;
                    self.arena.push_expr(
                        ExprKind::Unary {
                            op: UnaryOp::Delete,
                            arg: expr,
                        },
                        Span::new(start, end),
                    )
                }
                PrefixOp::Update(op, start) => {
                    self.check_simple_assign_target(expr, true)?;
                    self.arena.push_expr(
                        ExprKind::Update {
                            op,
                            prefix: true,
                            arg: expr,
                        },
                        Span::new(start, end),
                    )
                }
                PrefixOp::Await(start) => {
                    if self.is_module && self.top_level_code {
                        self.has_top_level_await = true;
                    }
                    self.arena
                        .push_expr(ExprKind::Await { arg: expr }, Span::new(start, end))
                }
            };
        }
        Ok(expr)
    }

    #[inline(never)]
    fn finish_postfix_update(&mut self, expr: ExprId, op: UpdateOp) -> Result<ExprId, JsError> {
        self.check_simple_assign_target(expr, true)?;
        let end_tok = self.bump()?;
        let span = Span::new(self.arena.expr(expr).span.start, end_tok.end);
        Ok(self.arena.push_expr(
            ExprKind::Update {
                op,
                prefix: false,
                arg: expr,
            },
            span,
        ))
    }

    fn assignment_op(&self) -> Option<AssignOp> {
        let op = match self.cur.kind {
            _ => return None,
        };
        Some(op)
    }

    fn binary_op(&self, allow_in: bool) -> Option<BinInfo> {
        let (kind, prec) = match self.cur.kind {
            _ => return None,
        };
        Some(BinInfo {
            kind,
            prec,
            right_assoc: prec == 11,
        })
    }

    pub(crate) fn token_starts_expression(&self) -> bool {
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BinKind {
    Binary(BinaryOp),
    Logical(LogicalOp),
    RelationalIn,
}

#[derive(Clone, Copy)]
struct BinInfo {
    kind: BinKind,
    prec: u8,
    right_assoc: bool,
}
