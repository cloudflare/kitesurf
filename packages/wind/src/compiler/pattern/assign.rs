// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Assignment expression entry points.

use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::expr::{TargetUse, compound_binary, unwrap_paren};
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::*;

impl<'a> Compiler<'a> {
    /// Emits the shared target dispatch and returns the unwrapped target when the assignment
    /// still needs the plain path.
    fn dispatch_assign_target(
        &mut self,
        dst: Option<u8>,
        op: AssignOp,
        target: ExprId,
        value: ExprId,
        span: Span,
    ) -> Result<Option<ExprId>, JsError> {
        let target = unwrap_paren(self.arena, target);
        if self.call_target_throws(target, span)? {
            return Ok(None);
        }
        if let ExprKind::Member {
            object, property, ..
        } = self.arena.expr(target).kind
            && matches!(self.arena.expr(object).kind, ExprKind::Super)
        {
            if let Some(dst) = dst {
                self.emit_super_assign(dst, op, property, value, span)?;
            } else {
                let mark = self.temp_mark();
                let tmp = self.alloc_temp(span)?;
                let result = self.emit_super_assign(tmp, op, property, value, span);
                self.free_temps(mark);
                result?;
            }
            return Ok(None);
        }
        if matches!(
            self.arena.expr(target).kind,
            ExprKind::Array { .. } | ExprKind::Object { .. }
        ) {
            let mark = self.temp_mark();
            let tmp = self.alloc_temp(span)?;
            self.compile_expr_to(value, tmp)?;
            let value_span = self.arena.expr(value).span;
            let result = self.assign_pattern_value(target, tmp, value_span);
            if let Some(dst) = dst
                && result.is_ok()
            {
                self.emit_mov(dst, tmp, span);
            }
            self.free_temps(mark);
            result?;
            return Ok(None);
        }
        Ok(Some(target))
    }

    #[optimize(size)]
    pub(crate) fn emit_assign(
        &mut self,
        dst: u8,
        op: AssignOp,
        target: ExprId,
        value: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let raw_target = target;
        let inferred = self.identifier_name(raw_target);
        let Some(target) = self.dispatch_assign_target(Some(dst), op, target, value, span)? else {
            return Ok(());
        };
        if op == AssignOp::Assign {
            return self.emit_plain_assign(dst, target, value, inferred, span);
        }
        if matches!(op, AssignOp::And | AssignOp::Or | AssignOp::Nullish) {
            return self.emit_logical_assign(dst, op, raw_target, value, span);
        }
        let binary = compound_binary(op).ok_or_else(|| {
            JsError::new(
                crate::error::ErrorKind::InternalError,
                "unsupported compound assignment",
            )
        })?;
        if let Some(reg) = self.writable_local(target)? {
            if let Some(imm) = self.add_imm(binary, value) {
                self.emit_abci(Opcode::AddIntImm, reg, reg, imm, span);
                self.emit_mov(dst, reg, span);
                return Ok(());
            }
            self.compile_local_compound((target, reg), binary, value, span)?;
            self.emit_mov(dst, reg, span);
            return Ok(());
        }
        let mark = self.temp_mark();
        let lv = self.prepare_lvalue(target, span, self.update_use(value))?;
        let old = self.alloc_temp(span)?;
        self.load_lvalue(&lv, old, span)?;
        let new_reg = match self.is_scratch_reg(dst) {
            true => dst,
            false => self.alloc_temp(span)?,
        };
        self.emit_binary_value(new_reg, binary, old, value, span)?;
        self.store_lvalue(&lv, new_reg, span)?;
        self.emit_mov(dst, new_reg, span);
        self.free_temps(mark);
        Ok(())
    }

    /// Assigns to a pattern inside an expression. The iterators of the pattern live in locals, and
    /// the next argument of a call needs the register right after this one.
    fn assign_pattern_value(
        &mut self,
        target: ExprId,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let (locals, wide) = (self.ctx().locals_next, self.ctx().wide_locals_next);
        self.assign_destructure_expr(target, value_reg, span)?;
        self.restore_locals(locals, wide);
        Ok(())
    }

    #[optimize(size)]
    pub(crate) fn emit_discard_assign(
        &mut self,
        target: ExprId,
        op: AssignOp,
        value: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let raw_target = target;
        let Some(target) = self.dispatch_assign_target(None, op, target, value, span)? else {
            return Ok(());
        };
        if let ExprKind::Identifier(atom) = self.arena.expr(target).kind
            && let Some(reg) = self.writable_local(target)?
        {
            if op == AssignOp::Assign {
                self.note_local_string_init(reg, value);
                let name = (matches!(self.arena.expr(raw_target).kind, ExprKind::Identifier(_))
                    && self.is_anonymous_function_definition(value))
                .then_some(atom);
                return self.compile_local_store(value, reg, name, span);
            }
            if matches!(op, AssignOp::And | AssignOp::Or | AssignOp::Nullish) {
                let mark = self.temp_mark();
                let tmp = self.alloc_temp(span)?;
                let result = self.emit_logical_assign(tmp, op, raw_target, value, span);
                self.free_temps(mark);
                return result;
            }
            if let Some(binary) = compound_binary(op) {
                if let Some(imm) = self.add_imm(binary, value) {
                    self.emit_abci(Opcode::AddIntImm, reg, reg, imm, span);
                    return Ok(());
                }
                if binary == BinaryOp::Add && self.ctx().tail_append_reg == Some(reg) {
                    return self.emit_tail_append(reg, value, span);
                }
                return self.compile_local_compound((target, reg), binary, value, span);
            }
        }
        if op == AssignOp::Assign && matches!(self.arena.expr(target).kind, ExprKind::Identifier(_))
        {
            let inferred = self.identifier_name(raw_target);
            let mark = self.temp_mark();
            let tmp = self.alloc_temp(span)?;
            let result = self.emit_plain_assign(tmp, target, value, inferred, span);
            self.free_temps(mark);
            return result;
        }
        if op == AssignOp::Assign {
            let mark = self.temp_mark();
            let lv = self.prepare_lvalue(target, span, TargetUse::Store(value))?;
            let result = match self.try_direct_local(value)? {
                Some(reg) => self.store_lvalue(&lv, reg, span),
                None => {
                    let tmp = self.alloc_temp(span)?;
                    let compiled = self.compile_expr_to(value, tmp);
                    if compiled.is_ok() {
                        self.store_lvalue(&lv, tmp, span)
                    } else {
                        compiled
                    }
                }
            };
            self.free_temps(mark);
            return result;
        }
        let mark = self.temp_mark();
        let dst = self.alloc_temp(span)?;
        let result = self.emit_assign(dst, op, raw_target, value, span);
        self.free_temps(mark);
        result
    }

    fn emit_tail_append(&mut self, reg: u8, value: ExprId, span: Span) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let rhs = match self.try_direct_local(value)? {
            Some(src) if src != reg => src,
            _ => {
                let tmp = self.alloc_temp(span)?;
                self.compile_expr_to(value, tmp)?;
                tmp
            }
        };
        self.emit_ext(ExtOp::AppendLocal, u16::from(reg), u32::from(rhs), span);
        self.free_temps(mark);
        Ok(())
    }
}
