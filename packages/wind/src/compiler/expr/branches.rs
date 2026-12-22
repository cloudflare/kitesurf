// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Conditions, compiled for their jump. Nothing needs the value of a condition, so `&&`, `||`
//! and `!` become jumps and leave no value in a register.

use super::ops::fused_jump_op;
use super::{CHAIN_LOOP_THRESHOLD, unwrap_paren};
use crate::compiler::bytecode::{CompareTest, Opcode, PRIM_NULLISH, PrimKind, encode_abc, encode_abx};
use crate::compiler::const_fold::const_truthy;
use crate::compiler::emit::{Compiler, FixupKind};
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::{BinaryOp, ExprId, ExprKind, LogicalOp, UnaryOp};
use crate::tuning;
use crate::value::Value;

impl Compiler<'_> {
    /// Jumps to `label` when `expr` is falsy, and continues with the next instruction otherwise.
    pub(crate) fn emit_branch_false(
        &mut self,
        expr: ExprId,
        label: usize,
        span: Span,
    ) -> Result<(), JsError> {
        self.emit_branch(expr, label, false, span)
    }

    /// Tests at the end of a loop: jumps back to `start` when `expr` is truthy, and continues
    /// behind this code otherwise, which is where `end` is bound next.
    pub(crate) fn emit_loop_test(
        &mut self,
        expr: ExprId,
        (start, end): (usize, usize),
        span: Span,
    ) -> Result<(), JsError> {
        if tuning::LOOP_AT_END {
            return self.emit_branch(expr, start, true, span);
        }
        self.emit_branch(expr, end, false, span)?;
        self.emit_jmp_label(start, span);
        Ok(())
    }

    /// Returns what a constant condition such as that of `while (true)` always is.
    /// Reading one costs nothing, so it is neither loaded nor tested.
    pub(crate) fn constant_truth(&mut self, expr: ExprId) -> Option<bool> {
        self.const_expr_value(expr).map(const_truthy)
    }

    /// Jumps to `label` when the truth of `expr` is `when`.
    fn emit_branch(
        &mut self,
        expr: ExprId,
        label: usize,
        when: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let _guard = crate::nesting::guard()?;
        if tuning::LOOP_AT_END
            && let Some(truth) = self.constant_truth(expr)
        {
            if truth == when {
                self.emit_jmp_label(label, span);
            }
            return Ok(());
        }
        let id = unwrap_paren(self.arena, expr);
        let node = self.arena.expr(id);
        match node.kind {
            ExprKind::Unary {
                op: UnaryOp::Not,
                arg,
            } => return self.emit_branch(arg, label, !when, span),
            ExprKind::Logical { op, left, right }
                if op != LogicalOp::Nullish
                    && self.logical_chain_length(id) <= CHAIN_LOOP_THRESHOLD =>
            {
                // `a && b` is false as soon as `a` is, and `a || b` is true as soon as `a` is.
                // Otherwise `b` decides alone.
                let decided = op == LogicalOp::Or;
                if decided == when {
                    self.emit_branch(left, label, when, span)?;
                    return self.emit_branch(right, label, when, span);
                }
                let skip = self.new_label();
                self.emit_branch(left, skip, decided, span)?;
                self.emit_branch(right, label, when, span)?;
                self.bind_label(skip);
                return Ok(());
            }
            ExprKind::Binary { op, left, right } => {
                let (test, when) = match op {
                    BinaryOp::StrictEq => (CompareTest::StrictEq, when),
                    BinaryOp::StrictNeq => (CompareTest::StrictEq, !when),
                    BinaryOp::Eq => (CompareTest::LooseEq, when),
                    BinaryOp::Neq => (CompareTest::LooseEq, !when),
                    BinaryOp::Lt => (CompareTest::Lt, when),
                    BinaryOp::Le => (CompareTest::Le, when),
                    BinaryOp::Gt => (CompareTest::Gt, when),
                    BinaryOp::Ge => (CompareTest::Ge, when),
                    _ => return self.emit_truth_jump(id, label, when, span),
                };
                if matches!(test, CompareTest::StrictEq | CompareTest::LooseEq) {
                    for (value, constant) in [(left, right), (right, left)] {
                        if let Some(prim) = self.tested_prim(test, constant)? {
                            return self.emit_prim_jump(value, prim, label, when, span);
                        }
                    }
                }
                if let Some((test, left, right)) = self.unsigned_test(test, (left, right))? {
                    return self.emit_test_jump(test, (left, right), label, when, node.span);
                }
                let fused = fused_jump_op(op, false).filter(|_| !when);
                if let Some(fused) = fused {
                    return self.emit_fused_jump(fused, (left, right), label, node.span, span);
                }
                return self.emit_test_jump(test, (left, right), label, when, node.span);
            }
            _ => {}
        }
        self.emit_truth_jump(id, label, when, span)
    }

    fn emit_truth_jump(
        &mut self,
        expr: ExprId,
        label: usize,
        when: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let condition = self.operand_reg(expr)?.0;
        if when {
            self.emit_jmp_if_true_label(condition, label, span);
        } else {
            self.emit_jmp_if_false_label(condition, label, span);
        }
        self.free_temps(mark);
        Ok(())
    }

    /// Returns the constant that an equality test can name in its instruction. A loose test
    /// converts booleans, so only `null` and `undefined` qualify there, and match each other.
    fn tested_prim(&mut self, test: CompareTest, expr: ExprId) -> Result<Option<u16>, JsError> {
        let value = match self.arena.expr(unwrap_paren(self.arena, expr)).kind {
            ExprKind::Identifier(atom) if self.is_global_undefined(atom)? => Value::UNDEFINED,
            _ => match self.const_expr_value(expr) {
                Some(value) => value,
                None => return Ok(None),
            },
        };
        Ok(match test {
            CompareTest::LooseEq => value.is_nullish().then_some(PRIM_NULLISH),
            _ if value.is_undefined() => Some(PrimKind::Undefined as u16),
            _ if value.is_null() => Some(PrimKind::Null as u16),
            _ => value.as_bool().map(|value| match value {
                true => PrimKind::True as u16,
                false => PrimKind::False as u16,
            }),
        })
    }

    fn emit_prim_jump(
        &mut self,
        value: ExprId,
        prim: u16,
        label: usize,
        when: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let reg = self.operand_reg(value)?.0;
        let pc = self.ctx().code.len();
        self.emit_abx(Opcode::CmpPrimJmp, reg, prim, span);
        self.emit(CompareTest::StrictEq.payload(when), span);
        self.add_fixup(pc, label, FixupKind::ExtRel24);
        self.free_temps(mark);
        Ok(())
    }

    /// Compares two operands and jumps to `label` when the result is `when`.
    fn emit_test_jump(
        &mut self,
        test: CompareTest,
        (left, right): (ExprId, ExprId),
        label: usize,
        when: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let constant = self.const_u16_operand(right);
        let lreg = self.prepare_binary_left(left, right, span)?;
        let pc = match constant {
            Some(imm) => {
                let pc = self.ctx().code.len();
                self.emit_abx(Opcode::CmpImmJmp, lreg, imm, span);
                pc
            }
            None => {
                let rreg = self.operand_reg(right)?.0;
                let pc = self.ctx().code.len();
                self.emit_abc(Opcode::CmpJmp, lreg, rreg, 0, span);
                pc
            }
        };
        self.emit(test.payload(when), span);
        self.add_fixup(pc, label, FixupKind::ExtRel24);
        self.free_temps(mark);
        Ok(())
    }

    /// Jumps to `label` when `subject` equals the test of a `case`.
    /// Every constant except a string or a large number is part of the instruction.
    pub(crate) fn emit_case_jump(
        &mut self,
        subject: u8,
        test: ExprId,
        label: usize,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let header = if let Some(prim) = self.tested_prim(CompareTest::StrictEq, test)? {
            encode_abx(Opcode::CmpPrimJmp, subject, prim)
        } else if let Some(imm) = self.const_u16_operand(test) {
            encode_abx(Opcode::CmpImmJmp, subject, imm)
        } else {
            encode_abc(Opcode::CmpJmp, subject, self.operand_reg(test)?.0, 0)
        };
        let pc = self.ctx().code.len();
        self.emit_op(header, span);
        self.emit(CompareTest::StrictEq.payload(true), span);
        self.add_fixup(pc, label, FixupKind::ExtRel24);
        self.free_temps(mark);
        Ok(())
    }

    /// Compares two operands and jumps to `label` when the result is false.
    fn emit_fused_jump(
        &mut self,
        fused: Opcode,
        (left, right): (ExprId, ExprId),
        label: usize,
        operand_span: Span,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let constant = self.const_u16_operand(right);
        let lreg = self.prepare_binary_left(left, right, operand_span)?;
        if let Some(imm) = constant {
            let imm_op = match fused {
                Opcode::LtJmpFalse => Opcode::LtJmpFalseImm,
                Opcode::LeJmpFalse => Opcode::LeJmpFalseImm,
                _ => Opcode::EqJmpFalseImm,
            };
            let pc = self.ctx().code.len();
            self.emit_abx(imm_op, lreg, imm, span);
            self.emit(0, span);
            self.add_fixup(pc, label, FixupKind::ExtRel24);
        } else {
            let rreg = self.operand_reg(right)?.0;
            let pc = self.ctx().code.len();
            self.emit_abci(fused, lreg, rreg, 0, span);
            let kind = FixupKind::Fused {
                op: fused,
                a: lreg,
                b: rreg,
            };
            self.add_fixup(pc, label, kind);
        }
        self.free_temps(mark);
        Ok(())
    }

    fn const_u16_operand(&mut self, expr: ExprId) -> Option<u16> {
        let value = self.const_expr_value(expr)?;
        if !value.is_i32() {
            return None;
        }
        let int = value.as_i32_unchecked();
        if (0..=u16::MAX as i32).contains(&int) {
            Some(int as u16)
        } else {
            None
        }
    }
}
