// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `return` statements and the bodies of short arrow functions.

use super::Ctx;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::expr::unwrap_paren;
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::{ExprId, ExprKind, LogicalOp};

type R = Result<(), JsError>;

impl Compiler<'_> {
    fn is_suspendable(&self) -> bool {
        self.ctx().flags & (ChunkFlags::GENERATOR | ChunkFlags::ASYNC) != 0
    }

    pub(super) fn compile_return(&mut self, arg: ExprId, span: Span, ctx: &Ctx) -> R {
        let finalized = ctx.finalizers.last().map(|frame| frame.value_reg);
        if arg.is_none() && finalized.is_none() {
            self.emit_abx(Opcode::Return, 0, RETURN_UNDEFINED, span);
            return Ok(());
        }
        if finalized.is_none() && !self.is_suspendable() {
            return self.emit_returned_value(arg, span);
        }
        let mark = self.temp_mark();
        let reg = match finalized {
            Some(reg) => reg,
            None => self.alloc_temp(span)?,
        };
        let async_gen = self.ctx().flags & (ChunkFlags::GENERATOR | ChunkFlags::ASYNC)
            == (ChunkFlags::GENERATOR | ChunkFlags::ASYNC);
        if arg.is_none() {
            self.emit_undefined(reg, span);
        } else if !async_gen && let Some(local) = self.try_direct_local(arg)? {
            if finalized.is_some() {
                self.emit_mov(reg, local, span);
            } else {
                self.emit_abx(Opcode::Return, local, 0, span);
                self.free_temps(mark);
                return Ok(());
            }
        } else {
            self.compile_expr_to(arg, reg)?;
            if async_gen {
                self.emit_await_op(reg, reg, span);
            }
        }
        self.free_temps(mark);
        if finalized.is_some() {
            return self.emit_finalizer_return(ctx, reg, span);
        }
        self.emit_abx(Opcode::Return, reg, 0, span);
        Ok(())
    }

    /// Compiles the body of an arrow function that is only an expression.
    /// The instructions of a suspendable function have to stay in one piece.
    pub(crate) fn emit_expression_body(&mut self, body: ExprId, span: Span) -> R {
        match self.is_suspendable() {
            true => self.emit_single_return(body, span),
            false => self.emit_returned_value(body, span),
        }
    }

    /// Returns the value of `expr`. Every arm of a choice returns on its own, so none of them has
    /// to put its value where the others do.
    fn emit_returned_value(&mut self, mut expr: ExprId, span: Span) -> R {
        let _guard = crate::nesting::guard()?;
        let arena = self.arena;
        loop {
            let other = self.new_label();
            match arena.expr(unwrap_paren(arena, expr)).kind {
                ExprKind::Conditional {
                    test,
                    consequent,
                    alternate,
                } => {
                    self.emit_branch_false(test, other, span)?;
                    self.emit_returned_value(consequent, span)?;
                    expr = alternate;
                }
                ExprKind::Logical { op, left, right } => {
                    let Some(reg) = self.named_register(left)? else {
                        break;
                    };
                    match op {
                        LogicalOp::And => self.emit_jmp_if_true_label(reg, other, span),
                        LogicalOp::Or => self.emit_jmp_if_false_label(reg, other, span),
                        LogicalOp::Nullish => {
                            self.emit_ext_nullish_jump(ExtOp::JmpIfNullish, reg, other, span);
                        }
                    }
                    self.emit_abx(Opcode::Return, reg, 0, span);
                    expr = right;
                }
                _ => break,
            }
            self.bind_label(other);
        }
        self.emit_single_return(expr, span)
    }

    fn emit_single_return(&mut self, expr: ExprId, span: Span) -> R {
        let mark = self.temp_mark();
        let reg = self.operand_reg(expr)?.0;
        self.emit_abx(Opcode::Return, reg, 0, span);
        self.free_temps(mark);
        Ok(())
    }

    /// Returns the register of `expr` if that is only the name of a local.
    pub(crate) fn named_register(&mut self, expr: ExprId) -> Result<Option<u8>, JsError> {
        let named = self.arena.expr(unwrap_paren(self.arena, expr));
        match named.kind {
            ExprKind::Identifier(_) => self.try_direct_local(expr),
            _ => Ok(None),
        }
    }
}
