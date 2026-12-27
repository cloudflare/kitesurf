// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::compiler::bytecode::{BinaryConstOp, Opcode};
use crate::compiler::emit::Compiler;
use crate::compiler::expr::unwrap_paren;
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::{ExprId, ExprKind, MemberProp, UpdateOp};
use crate::value::Value;

/// The step that an update operator applies to the numeric value.
pub(crate) fn update_imm(op: UpdateOp) -> i8 {
    match op {
        UpdateOp::Increment => 1,
        UpdateOp::Decrement => -1,
    }
}

impl Compiler<'_> {
    #[optimize(size)]
    pub(crate) fn emit_update_ast(
        &mut self,
        dst: u8,
        op: UpdateOp,
        prefix: bool,
        arg: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let imm = update_imm(op);
        let target = unwrap_paren(self.arena, arg);
        if self.call_target_throws(target, span)? {
            return Ok(());
        }
        if let ExprKind::Member {
            object, property, ..
        } = self.arena.expr(target).kind
            && matches!(self.arena.expr(object).kind, ExprKind::Super)
        {
            return self.emit_super_update(dst, op, prefix, property, span);
        }
        if let Some(reg) = self.writable_local(target)? {
            return self.emit_update_local(dst, reg, imm, prefix, span);
        }
        let mark = self.temp_mark();
        let lv = self.prepare_lvalue(target, span, self.update_use(ExprId::NONE))?;
        let old = match self.is_scratch_reg(dst) && !prefix {
            true => dst,
            false => self.alloc_temp(span)?,
        };
        self.load_lvalue(&lv, old, span)?;
        let new_reg = match self.is_scratch_reg(dst) && prefix {
            true => dst,
            false => self.alloc_temp(span)?,
        };
        self.emit_update_step(new_reg, old, op, prefix, span)?;
        self.store_lvalue(&lv, new_reg, span)?;
        self.emit_mov(dst, if prefix { new_reg } else { old }, span);
        self.free_temps(mark);
        Ok(())
    }

    /// Writes ToNumeric(`old`) +/- 1 to `new_reg`; postfix first converts `old` in place, as it
    /// is the result, so the step reads a numeric value and valueOf runs once.
    fn emit_update_step(
        &mut self,
        new_reg: u8,
        old: u8,
        op: UpdateOp,
        prefix: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let spec = BinaryConstOp::NumericSub;
        if !prefix {
            self.emit_binary_const(old, spec, old, Value::from_i32(0), false, span)?;
        }
        let step = Value::from_i32(if op == UpdateOp::Increment { -1 } else { 1 });
        self.emit_binary_const(new_reg, spec, old, step, false, span)
    }

    fn emit_update_local(
        &mut self,
        dst: u8,
        reg: u8,
        imm: i8,
        prefix: bool,
        span: Span,
    ) -> Result<(), JsError> {
        if prefix {
            self.emit_abci(Opcode::UpdateNumeric, reg, reg, imm, span);
            self.emit_mov(dst, reg, span);
        } else {
            self.emit_abci(Opcode::UpdateNumeric, dst, reg, 0, span);
            if dst != reg {
                self.emit_abci(Opcode::UpdateNumeric, reg, dst, imm, span);
            }
        }
        Ok(())
    }

    #[optimize(size)]
    fn emit_super_update(
        &mut self,
        dst: u8,
        op: UpdateOp,
        prefix: bool,
        property: MemberProp,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let (recv, base, key) = self.emit_super_lvalue(property, span)?;
        let old = self.alloc_temp(span)?;
        self.emit_super_get(old, base, key, recv, span);
        let new_reg = self.alloc_temp(span)?;
        self.emit_update_step(new_reg, old, op, prefix, span)?;
        self.emit_super_set(base, key, new_reg, recv, span);
        self.emit_mov(dst, if prefix { new_reg } else { old }, span);
        self.free_temps(mark);
        Ok(())
    }

    pub(crate) fn emit_update_discard_maybe(
        &mut self,
        op: UpdateOp,
        arg: ExprId,
        span: Span,
    ) -> Result<bool, JsError> {
        if let Some(reg) = self.writable_local(arg)? {
            self.emit_abci(Opcode::UpdateNumeric, reg, reg, update_imm(op), span);
            return Ok(true);
        }
        Ok(false)
    }
}
