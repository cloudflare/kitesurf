// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pratt expression parser: assignment, conditional, binary, unary, update.

mod arrow;
mod lhs;
mod object;
mod primary;

pub(crate) use object::ParsedKey;

use super::ast::{AssignOp, BinaryOp, ExprId, ExprKind, LogicalOp, UnaryOp, UpdateOp};
use super::lexer::{Kw, Punct, TokenKind};
use super::{MAX_CHAIN_LENGTH, Parser};
use crate::parser::PError as JsError;
use crate::error::Span;

#[derive(Clone, Copy, PartialEq, Eq)]
enum LogicalMask {
    None,
    AndOr,
    Nullish,
}

#[derive(Clone, Copy)]
enum PrefixOp {
    Unary(UnaryOp, u32),
    Delete(u32),
    Update(UpdateOp, u32),
    Await(u32),
}

impl Parser<'_> {
    /// Brackets lift the `for` head's ban on `in`.
    pub(crate) fn with_in_allowed<T>(
        &mut self,
        parse: impl FnOnce(&mut Self) -> Result<T, JsError>,
    ) -> Result<T, JsError> {
        let saved = std::mem::replace(&mut self.allow_in, true);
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
        let mut items: smallvec::SmallVec<[ExprId; 4]> = smallvec::SmallVec::new();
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
        let ident_candidate = matches!(self.cur.kind, TokenKind::Ident { .. }) && {
            let next_byte = self.lexer.bytes.get(span.end as usize).copied();
            let maybe_arrow = matches!(
                next_byte,
                None | Some(b' ' | b'\t' | b'\n' | b'\r' | b'/' | b'=' | b'\\')
            ) || next_byte.is_some_and(|b| b >= 0x80);
            let potential = maybe_arrow
                && arrow::after_ident_arrow_possible(self.lexer.bytes, span.end as usize)
                    .unwrap_or(true);
            potential
                || (span.end - span.start == 5
                    && self.lexer.bytes.get(span.start as usize) == Some(&b'a')
                    && self.at_contextual("async"))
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
            self.check_assign_target(left, true, true)?;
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

    fn parse_conditional_chain(&mut self, first_test: ExprId) -> Result<ExprId, JsError> {
        let mut arms: Vec<(ExprId, ExprId)> = Vec::new();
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

    fn build_conditional_chain(
        &mut self,
        arms: Vec<(ExprId, ExprId)>,
        alternate: ExprId,
    ) -> ExprId {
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
        self.parse_binary_expression_inner(min_prec, allow_in)
    }

    fn parse_binary_expression_inner(
        &mut self,
        min_prec: u8,
        allow_in: bool,
    ) -> Result<ExprId, JsError> {
        let mut left = self.parse_unary_expression()?;
        while let Some(info) = self.binary_op(allow_in) {
            if info.prec < min_prec {
                break;
            }
            if self.is_private_name(left) && info.kind != BinKind::RelationalIn {
                return Err(JsError::syntax(
                    "Unexpected private identifier",
                    self.cur.span,
                ));
            }
            if info.right_assoc {
                let mut operands: smallvec::SmallVec<[ExprId; 4]> = smallvec::SmallVec::new();
                operands.push(left);
                let mut links = 0u32;
                loop {
                    let op_span = self.cur.span;
                    self.bump()?;
                    let right = self.parse_unary_expression()?;
                    if self.is_private_name(right) {
                        return Err(JsError::syntax(
                            "Unexpected private identifier",
                            self.arena.expr(right).span,
                        ));
                    }
                    operands.push(right);
                    links += 1;
                    if links > MAX_CHAIN_LENGTH {
                        return Err(self.depth_limit_error(op_span));
                    }
                    let Some(next) = self.binary_op(allow_in) else {
                        break;
                    };
                    if !next.right_assoc || next.prec != info.prec {
                        break;
                    }
                }
                let mut acc = operands.pop().unwrap_or(left);
                while let Some(left_operand) = operands.pop() {
                    acc = self.combine_binary(left_operand, info, acc)?;
                }
                left = acc;
                continue;
            }
            self.bump()?;
            let right = self.parse_binary_expression(info.prec + 1, allow_in)?;
            left = self.combine_binary(left, info, right)?;
        }
        if self.is_private_name(left) {
            return Err(JsError::syntax(
                "Unexpected private identifier",
                self.arena.expr(left).span,
            ));
        }
        Ok(left)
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
            return Err(JsError::syntax(
                "Unary operator used immediately before exponentiation expression",
                self.arena.expr(left).span,
            ));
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
        let want = match op {
            LogicalOp::Nullish => LogicalMask::Nullish,
            LogicalOp::And | LogicalOp::Or => LogicalMask::AndOr,
        };
        for id in [left, right] {
            let mask = self.logical_mask(id);
            if mask != LogicalMask::None && mask != want {
                return Err(JsError::syntax(
                    "Cannot mix '??' with '&&' or '||' without parentheses",
                    self.arena.expr(id).span,
                ));
            }
        }
        Ok(())
    }

    fn logical_mask(&self, id: ExprId) -> LogicalMask {
        match &self.arena.expr(id).kind {
            ExprKind::Logical { op, .. } => match op {
                LogicalOp::Nullish => LogicalMask::Nullish,
                LogicalOp::And | LogicalOp::Or => LogicalMask::AndOr,
            },
            _ => LogicalMask::None,
        }
    }

    pub(crate) fn parse_unary_expression(&mut self) -> Result<ExprId, JsError> {
        self.push_depth(self.cur.span)?;
        let res = self.parse_unary_expression_inner();
        self.pop_depth();
        res
    }

    fn parse_unary_expression_inner(&mut self) -> Result<ExprId, JsError> {
        let prefixed = match self.cur.kind {
            TokenKind::Punct(
                Punct::Plus
                | Punct::Minus
                | Punct::Not
                | Punct::Tilde
                | Punct::PlusPlus
                | Punct::MinusMinus,
            )
            | TokenKind::Keyword(Kw::Delete | Kw::Void | Kw::Typeof) => true,
            _ => self.ctx.allow_await && self.at_contextual("await"),
        };
        if prefixed {
            self.parse_prefixed_expression()
        } else {
            self.parse_postfix_expression()
        }
    }

    fn parse_postfix_expression(&mut self) -> Result<ExprId, JsError> {
        let mut expr = self.parse_lhs_expression()?;
        if !self.cur.line_terminator_before
            && (self.at_punct(Punct::PlusPlus) || self.at_punct(Punct::MinusMinus))
        {
            let op = if self.at_punct(Punct::PlusPlus) {
                UpdateOp::Increment
            } else {
                UpdateOp::Decrement
            };
            self.check_simple_assign_target(expr, true)?;
            let end_tok = self.bump()?;
            let span = Span::new(self.arena.expr(expr).span.start, end_tok.end);
            expr = self.arena.push_expr(
                ExprKind::Update {
                    op,
                    prefix: false,
                    arg: expr,
                },
                span,
            );
        }
        Ok(expr)
    }

    /// The list of operators stays out of the usual way, which every nested expression repeats.
    #[inline(never)]
    fn parse_prefixed_expression(&mut self) -> Result<ExprId, JsError> {
        let mut ops: smallvec::SmallVec<[PrefixOp; 8]> = smallvec::SmallVec::new();
        loop {
            let start = self.cur.span.start;
            match self.cur.kind {
                TokenKind::Punct(Punct::Plus) => {
                    self.bump()?;
                    ops.push(PrefixOp::Unary(UnaryOp::Plus, start));
                }
                TokenKind::Punct(Punct::Minus) => {
                    self.bump()?;
                    ops.push(PrefixOp::Unary(UnaryOp::Minus, start));
                }
                TokenKind::Punct(Punct::Not) => {
                    self.bump()?;
                    ops.push(PrefixOp::Unary(UnaryOp::Not, start));
                }
                TokenKind::Punct(Punct::Tilde) => {
                    self.bump()?;
                    ops.push(PrefixOp::Unary(UnaryOp::BitNot, start));
                }
                TokenKind::Keyword(Kw::Delete) => {
                    self.bump()?;
                    ops.push(PrefixOp::Delete(start));
                }
                TokenKind::Keyword(Kw::Void) => {
                    self.bump()?;
                    ops.push(PrefixOp::Unary(UnaryOp::Void, start));
                }
                TokenKind::Keyword(Kw::Typeof) => {
                    self.bump()?;
                    ops.push(PrefixOp::Unary(UnaryOp::Typeof, start));
                }
                TokenKind::Punct(Punct::PlusPlus) | TokenKind::Punct(Punct::MinusMinus) => {
                    let op = if self.at_punct(Punct::PlusPlus) {
                        UpdateOp::Increment
                    } else {
                        UpdateOp::Decrement
                    };
                    self.bump()?;
                    ops.push(PrefixOp::Update(op, start));
                }
                _ if self.at_contextual("await") && self.ctx.allow_await => {
                    self.bump()?;
                    ops.push(PrefixOp::Await(start));
                }
                _ => break,
            }
            if ops.len() as u32 > MAX_CHAIN_LENGTH {
                return Err(self.depth_limit_error(Span::new(start, start)));
            }
        }
        let mut expr = self.parse_postfix_expression()?;
        for op in ops.into_iter().rev() {
            let end = self.arena.expr(expr).span.end;
            expr = match op {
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
                PrefixOp::Await(start) => self
                    .arena
                    .push_expr(ExprKind::Await { arg: expr }, Span::new(start, end)),
            };
        }
        Ok(expr)
    }

    fn assignment_op(&self) -> Option<AssignOp> {
        let op = match self.cur.kind {
            TokenKind::Punct(Punct::Assign) => AssignOp::Assign,
            TokenKind::Punct(Punct::PlusAssign) => AssignOp::Add,
            TokenKind::Punct(Punct::MinusAssign) => AssignOp::Sub,
            TokenKind::Punct(Punct::StarAssign) => AssignOp::Mul,
            TokenKind::Punct(Punct::SlashAssign) => AssignOp::Div,
            TokenKind::Punct(Punct::PercentAssign) => AssignOp::Mod,
            TokenKind::Punct(Punct::StarStarAssign) => AssignOp::Exp,
            TokenKind::Punct(Punct::ShlAssign) => AssignOp::Shl,
            TokenKind::Punct(Punct::ShrAssign) => AssignOp::Shr,
            TokenKind::Punct(Punct::UshrAssign) => AssignOp::Ushr,
            TokenKind::Punct(Punct::BitAndAssign) => AssignOp::BitAnd,
            TokenKind::Punct(Punct::BitOrAssign) => AssignOp::BitOr,
            TokenKind::Punct(Punct::BitXorAssign) => AssignOp::BitXor,
            TokenKind::Punct(Punct::AndAndAssign) => AssignOp::And,
            TokenKind::Punct(Punct::OrOrAssign) => AssignOp::Or,
            TokenKind::Punct(Punct::NullishAssign) => AssignOp::Nullish,
            _ => return None,
        };
        Some(op)
    }

    fn binary_op(&self, allow_in: bool) -> Option<BinInfo> {
        let kind = match self.cur.kind {
            TokenKind::Punct(Punct::OrOr) => BinKind::Logical(LogicalOp::Or),
            TokenKind::Punct(Punct::QuestionQuestion) => BinKind::Logical(LogicalOp::Nullish),
            TokenKind::Punct(Punct::AndAnd) => BinKind::Logical(LogicalOp::And),
            TokenKind::Punct(Punct::BitOr) => BinKind::Binary(BinaryOp::BitOr),
            TokenKind::Punct(Punct::BitXor) => BinKind::Binary(BinaryOp::BitXor),
            TokenKind::Punct(Punct::BitAnd) => BinKind::Binary(BinaryOp::BitAnd),
            TokenKind::Punct(Punct::EqEq) => BinKind::Binary(BinaryOp::Eq),
            TokenKind::Punct(Punct::Neq) => BinKind::Binary(BinaryOp::Neq),
            TokenKind::Punct(Punct::EqEqEq) => BinKind::Binary(BinaryOp::StrictEq),
            TokenKind::Punct(Punct::NeqEq) => BinKind::Binary(BinaryOp::StrictNeq),
            TokenKind::Punct(Punct::Lt) => BinKind::Binary(BinaryOp::Lt),
            TokenKind::Punct(Punct::Le) => BinKind::Binary(BinaryOp::Le),
            TokenKind::Punct(Punct::Gt) => BinKind::Binary(BinaryOp::Gt),
            TokenKind::Punct(Punct::Ge) => BinKind::Binary(BinaryOp::Ge),
            TokenKind::Keyword(Kw::Instanceof) => BinKind::Binary(BinaryOp::Instanceof),
            TokenKind::Keyword(Kw::In) if allow_in => BinKind::RelationalIn,
            TokenKind::Punct(Punct::Shl) => BinKind::Binary(BinaryOp::Shl),
            TokenKind::Punct(Punct::Shr) => BinKind::Binary(BinaryOp::Shr),
            TokenKind::Punct(Punct::Ushr) => BinKind::Binary(BinaryOp::Ushr),
            TokenKind::Punct(Punct::Plus) => BinKind::Binary(BinaryOp::Add),
            TokenKind::Punct(Punct::Minus) => BinKind::Binary(BinaryOp::Sub),
            TokenKind::Punct(Punct::Star) => BinKind::Binary(BinaryOp::Mul),
            TokenKind::Punct(Punct::Slash) => BinKind::Binary(BinaryOp::Div),
            TokenKind::Punct(Punct::Percent) => BinKind::Binary(BinaryOp::Mod),
            TokenKind::Punct(Punct::StarStar) => BinKind::Binary(BinaryOp::Exp),
            _ => return None,
        };
        let prec = match kind {
            BinKind::Logical(LogicalOp::Or | LogicalOp::Nullish) => 1,
            BinKind::Logical(LogicalOp::And) => 2,
            BinKind::Binary(BinaryOp::BitOr) => 3,
            BinKind::Binary(BinaryOp::BitXor) => 4,
            BinKind::Binary(BinaryOp::BitAnd) => 5,
            BinKind::Binary(
                BinaryOp::Eq | BinaryOp::Neq | BinaryOp::StrictEq | BinaryOp::StrictNeq,
            ) => 6,
            BinKind::Binary(
                BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge | BinaryOp::Instanceof,
            )
            | BinKind::RelationalIn => 7,
            BinKind::Binary(BinaryOp::Shl | BinaryOp::Shr | BinaryOp::Ushr) => 8,
            BinKind::Binary(BinaryOp::Add | BinaryOp::Sub) => 9,
            BinKind::Binary(BinaryOp::Mul | BinaryOp::Div | BinaryOp::Mod) => 10,
            BinKind::Binary(BinaryOp::Exp) => 11,
            _ => 0,
        };
        Some(BinInfo {
            kind,
            prec,
            right_assoc: kind == BinKind::Binary(BinaryOp::Exp),
        })
    }

    pub(crate) fn token_starts_expression(&self) -> bool {
        match self.cur.kind {
            TokenKind::Eof => false,
            TokenKind::Ident { .. }
            | TokenKind::PrivateIdent { .. }
            | TokenKind::Number { .. }
            | TokenKind::BigInt
            | TokenKind::String
            | TokenKind::TemplateNoSub
            | TokenKind::TemplateHead
            | TokenKind::RegExp { .. } => true,
            TokenKind::Keyword(k) => matches!(
                k,
                Kw::This
                    | Kw::Super
                    | Kw::New
                    | Kw::Delete
                    | Kw::Void
                    | Kw::Typeof
                    | Kw::True
                    | Kw::False
                    | Kw::Null
                    | Kw::Function
                    | Kw::Class
                    | Kw::Import
            ),
            TokenKind::Punct(p) => matches!(
                p,
                Punct::LBrace
                    | Punct::LBracket
                    | Punct::LParen
                    | Punct::Plus
                    | Punct::Minus
                    | Punct::Not
                    | Punct::Tilde
                    | Punct::PlusPlus
                    | Punct::MinusMinus
                    | Punct::Slash
                    | Punct::SlashAssign
            ),
            _ => false,
        }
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
