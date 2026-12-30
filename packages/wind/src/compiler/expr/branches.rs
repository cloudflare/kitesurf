// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Conditions, compiled for their jump. Nothing needs the value of a condition, so `&&`, `||`
//! and `!` become jumps and leave no value in a register.

use super::ops::fused_jump_op;
use super::{CHAIN_LOOP_THRESHOLD, unwrap_paren};
use crate::compiler::bytecode::{CompareTest, Opcode, PRIM_NULLISH, PRIM_TYPE, encode_abc, encode_abx};
use crate::compiler::case_table::strict_key;
use crate::compiler::const_fold::const_truthy;
use crate::compiler::emit::{Compiler, FixupKind};
use crate::compiler::scope::Resolved;
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::{BinaryOp, ExprId, ExprKind, LogicalOp, PoolStr, UnaryOp};
use crate::tuning;
use crate::value::Value;
use crate::vm::ops::TYPE_NAMES;

/// The operand of `CmpPrimJmp` for the type with this name.
pub(crate) fn type_operand(name: PoolStr<'_>) -> Option<u16> {
    let index = TYPE_NAMES.iter().position(|known| match name {
        PoolStr::Ascii(bytes) => known.as_bytes() == bytes,
        PoolStr::Utf16(units) => known.encode_utf16().eq(units.iter().copied()),
    })?;
    Some(PRIM_TYPE + index as u16)
}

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
    #[optimize(size)]
    pub(crate) fn emit_branch(
        &mut self,
        mut expr: ExprId,
        label: usize,
        mut when: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let _guard = crate::nesting::guard()?;
        loop {
            let id = unwrap_paren(self.arena, expr);
            match self.arena.expr(id).kind {
                ExprKind::Unary {
                    op: UnaryOp::Not,
                    arg,
                } => {
                    when = !when;
                    expr = arg;
                }
                _ => break,
            }
        }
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
            ExprKind::Logical { op, left, right }
                if op != LogicalOp::Nullish
                    && self.chain_length(id, super::chains::ChainLink::Logical)
                        <= CHAIN_LOOP_THRESHOLD =>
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
                #[cfg(not(target_arch = "wasm32"))]
                if op == BinaryOp::Instanceof {
                    return self.emit_instanceof_jump((left, right), label, when, node.span);
                }
                let (mut test, when) = match op {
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
                if tuning::COMPARISONS
                    && matches!(test, CompareTest::StrictEq | CompareTest::LooseEq)
                    && let (Some(l_arg), Some(r_arg)) =
                        (self.typeof_value_arg(left)?, self.typeof_value_arg(right)?)
                {
                    let mark = self.temp_mark();
                    let lreg = self.prepare_binary_left(l_arg, r_arg, node.span)?;
                    let rreg = self.operand_reg(r_arg)?.0;
                    self.emit_register_test(
                        CompareTest::SameType,
                        (lreg, rreg),
                        label,
                        when,
                        node.span,
                    );
                    self.free_temps(mark);
                    return Ok(());
                }
                if test == CompareTest::LooseEq
                    && self.is_typeof_expr(left)
                    && self.is_typeof_expr(right)
                {
                    test = CompareTest::StrictEq;
                }
                if matches!(test, CompareTest::StrictEq | CompareTest::LooseEq)
                    && self.emit_constant_test(test, (left, right), label, when, span)?
                {
                    return Ok(());
                }
                if let Some((test, left, right)) = self.unsigned_test(test, (left, right))? {
                    return self.emit_test_jump(test, (left, right), label, when, node.span);
                }
                if self.const_u16_operand(right).is_none()
                    && let Some(flipped) = flip_compare_test(test)
                    && let Some(imm) = self.const_u16_operand(left)
                {
                    return self.emit_left_imm_jump(
                        flipped,
                        (right, imm),
                        label,
                        when,
                        (node.span, span),
                    );
                }
                let fused = fused_jump_op(op, false).filter(|_| !when);
                if let Some(fused) = fused {
                    return self.emit_fused_jump(fused, (left, right), label, node.span, span);
                }
                return self.emit_test_jump(test, (left, right), label, when, node.span);
            }
            ExprKind::Conditional {
                test,
                consequent,
                alternate,
            } if self.chain_length(id, super::chains::ChainLink::Conditional)
                <= CHAIN_LOOP_THRESHOLD =>
            {
                // Jump straight from each arm instead of building a boolean, while keeping
                // long ternary chains on the iterative path so compilation stack stays bounded.
                let alt_label = self.new_label();
                let done_label = self.new_label();
                self.emit_branch_false(test, alt_label, span)?;
                self.emit_branch(consequent, label, when, span)?;
                self.emit_jmp_label(done_label, span);
                self.bind_label(alt_label);
                self.emit_branch(alternate, label, when, span)?;
                self.bind_label(done_label);
                return Ok(());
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

    fn is_typeof_expr(&self, expr: ExprId) -> bool {
        matches!(
            self.arena.expr(unwrap_paren(self.arena, expr)).kind,
            ExprKind::Unary {
                op: UnaryOp::Typeof,
                ..
            }
        )
    }

    /// Returns the operand of a `typeof` expression when evaluating it directly is safe.
    /// Global and dynamic identifiers stay out because `typeof missing` must not throw.
    fn typeof_value_arg(&mut self, expr: ExprId) -> Result<Option<ExprId>, JsError> {
        let ExprKind::Unary {
            op: UnaryOp::Typeof,
            arg,
        } = self.arena.expr(unwrap_paren(self.arena, expr)).kind
        else {
            return Ok(None);
        };
        if let ExprKind::Identifier(atom) = self.arena.expr(unwrap_paren(self.arena, arg)).kind
            && matches!(
                self.resolve_name(atom)?,
                Resolved::Global | Resolved::Dynamic { .. }
            )
        {
            return Ok(None);
        }
        Ok(Some(arg))
    }

    /// Returns what `typeof` is asked about in `test`, and the operand for the type that
    /// `constant` names. A global stays out, because it may be missing.
    #[optimize(size)]
    pub(crate) fn tested_type(
        &mut self,
        test: ExprId,
        constant: ExprId,
    ) -> Result<Option<(ExprId, u16)>, JsError> {
        let ExprKind::String(name) = self.arena.expr(unwrap_paren(self.arena, constant)).kind
        else {
            return Ok(None);
        };
        let Some(prim) = type_operand(self.strings.slice(name)) else {
            return Ok(None);
        };
        let Some(arg) = self.typeof_value_arg(test)? else {
            return Ok(None);
        };
        Ok(Some((arg, prim)))
    }

    #[optimize(size)]
    pub(crate) fn emit_typeof_eq(
        &mut self,
        dst: u8,
        op: BinaryOp,
        left: ExprId,
        right: ExprId,
        span: Span,
    ) -> Result<bool, JsError> {
        let found = match self.tested_type(left, right)? {
            Some(pair) => Some(pair),
            None => self.tested_type(right, left)?,
        };
        let Some((value, prim)) = found else {
            return Ok(false);
        };
        let equal = matches!(op, BinaryOp::Eq | BinaryOp::StrictEq);
        let mark = self.temp_mark();
        let reg = self.operand_reg(value)?.0;
        let src = if reg == dst {
            let tmp = self.alloc_temp(span)?;
            self.emit_mov(tmp, reg, span);
            tmp
        } else {
            reg
        };
        let end = self.new_label();
        self.emit_bool(equal, dst, span);
        let header = encode_abx(Opcode::CmpPrimJmp, src, prim);
        self.ctx_mut()
            .emit_test(header, CompareTest::StrictEq, end, true, span);
        self.emit_bool(!equal, dst, span);
        self.bind_label(end);
        self.free_temps(mark);
        Ok(true)
    }

    /// Tests an equality with a constant on either side, or returns false if there is none. A
    /// loose test converts most values, so only `null` and `undefined` qualify for it.
    #[optimize(size)]
    fn emit_constant_test(
        &mut self,
        test: CompareTest,
        (left, right): (ExprId, ExprId),
        label: usize,
        when: bool,
        span: Span,
    ) -> Result<bool, JsError> {
        for (value, constant) in [(left, right), (right, left)] {
            if let Some((value, prim)) = self.tested_type(value, constant)? {
                let mark = self.temp_mark();
                let header = encode_abx(Opcode::CmpPrimJmp, self.operand_reg(value)?.0, prim);
                self.ctx_mut()
                    .emit_test(header, CompareTest::StrictEq, label, when, span);
                self.free_temps(mark);
                return Ok(true);
            }
            // The name of a type is never equal to anything but the same text, so older code
            // that tests it with `==` gets the same answer from `===`.
            let strict = test == CompareTest::StrictEq
                || matches!(
                    self.arena.expr(unwrap_paren(self.arena, value)).kind,
                    ExprKind::Unary {
                        op: UnaryOp::Typeof,
                        ..
                    }
                );
            let Some(constant) = self
                .strict_constant(constant)?
                .filter(|constant| strict || constant.is_nullish())
            else {
                continue;
            };
            let mark = self.temp_mark();
            let reg = self.operand_reg(value)?.0;
            if !strict {
                let header = encode_abx(Opcode::CmpPrimJmp, reg, PRIM_NULLISH);
                self.ctx_mut()
                    .emit_test(header, CompareTest::StrictEq, label, when, span);
            } else if !self
                .ctx_mut()
                .emit_constant_jump(reg, constant, label, when, span)
            {
                let tmp = self.alloc_temp(span)?;
                self.emit_const_value(tmp, constant, span)?;
                self.emit_register_test(CompareTest::StrictEq, (reg, tmp), label, when, span);
            }
            self.free_temps(mark);
            return Ok(true);
        }
        Ok(false)
    }

    /// Returns the constant that `expr` always is, in the form that all equal numbers share.
    /// NaN counts as unknown, because no value is equal to it.
    pub(crate) fn strict_constant(&mut self, expr: ExprId) -> Result<Option<Value>, JsError> {
        let id = unwrap_paren(self.arena, expr);
        let value = match self.arena.expr(id).kind {
            ExprKind::String(text) => Some(self.pool_str_const_value(text)),
            ExprKind::Identifier(atom) if self.is_global_undefined(atom)? => Some(Value::UNDEFINED),
            _ => self.const_expr_value(id),
        };
        Ok(value.and_then(strict_key))
    }

    /// Compares two registers and jumps to `label` when the result is `when`. Unlike the older
    /// instructions for this, it reaches every label and can also jump on a true result.
    pub(crate) fn emit_register_test(
        &mut self,
        test: CompareTest,
        (left, right): (u8, u8),
        label: usize,
        when: bool,
        span: Span,
    ) {
        let header = encode_abc(Opcode::CmpJmp, left, right, 0);
        self.ctx_mut().emit_test(header, test, label, when, span);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[optimize(size)]
    fn emit_instanceof_jump(
        &mut self,
        (left, right): (ExprId, ExprId),
        label: usize,
        when: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let lreg = self.prepare_binary_left(left, right, span)?;
        let rreg = self.operand_reg(right)?.0;
        let header = encode_abc(Opcode::InstanceOfJmp, lreg, rreg, 0);
        self.ctx_mut()
            .emit_test(header, CompareTest::StrictEq, label, when, span);
        self.free_temps(mark);
        Ok(())
    }

    /// Compares two operands and jumps to `label` when the result is `when`.
    #[optimize(size)]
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
        match constant {
            Some(imm) => {
                let header = encode_abx(Opcode::CmpImmJmp, lreg, imm);
                self.ctx_mut().emit_test(header, test, label, when, span);
            }
            None => {
                let rreg = self.operand_reg(right)?.0;
                self.emit_register_test(test, (lreg, rreg), label, when, span);
            }
        }
        self.free_temps(mark);
        Ok(())
    }

    /// Compares two operands and jumps to `label` when the result is false.
    #[optimize(size)]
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

    /// Flips a left-side u16 constant comparison into a single immediate compare-and-jump.
    /// Safe because the constant is already a primitive integer, so coercion runs only on `right`.
    #[optimize(size)]
    fn emit_left_imm_jump(
        &mut self,
        flipped: CompareTest,
        (right, imm): (ExprId, u16),
        label: usize,
        when: bool,
        (operand_span, span): (Span, Span),
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let rreg = self.operand_reg(right)?.0;
        if !when && matches!(flipped, CompareTest::Lt | CompareTest::Le) {
            let imm_op = if flipped == CompareTest::Lt {
                Opcode::LtJmpFalseImm
            } else {
                Opcode::LeJmpFalseImm
            };
            let pc = self.ctx().code.len();
            self.emit_abx(imm_op, rreg, imm, span);
            self.emit(0, span);
            self.add_fixup(pc, label, FixupKind::ExtRel24);
        } else {
            let header = encode_abx(Opcode::CmpImmJmp, rreg, imm);
            self.ctx_mut()
                .emit_test(header, flipped, label, when, operand_span);
        }
        self.free_temps(mark);
        Ok(())
    }

    /// Reports whether `expr` always yields a boolean when it completes without throwing.
    /// Guarding `||`/`&&` with this preserves non-boolean short-circuit values unchanged.
    #[optimize(size)]
    pub(crate) fn is_boolean_expr(&self, expr: ExprId) -> bool {
        self.is_boolean_expr_depth(expr, 0)
    }

    #[optimize(size)]
    fn is_boolean_expr_depth(&self, expr: ExprId, depth: u8) -> bool {
        if expr.is_none() || depth > CHAIN_LOOP_THRESHOLD as u8 {
            return false;
        }
        let id = unwrap_paren(self.arena, expr);
        match self.arena.expr(id).kind {
            ExprKind::Boolean(_) => true,
            ExprKind::Unary {
                op: UnaryOp::Not | UnaryOp::Delete,
                ..
            } => true,
            ExprKind::Binary { op, .. } => matches!(
                op,
                BinaryOp::Eq
                    | BinaryOp::Neq
                    | BinaryOp::StrictEq
                    | BinaryOp::StrictNeq
                    | BinaryOp::Lt
                    | BinaryOp::Le
                    | BinaryOp::Gt
                    | BinaryOp::Ge
                    | BinaryOp::In
                    | BinaryOp::Instanceof
            ),
            ExprKind::Logical {
                op: LogicalOp::And | LogicalOp::Or,
                left,
                right,
            } => {
                self.is_boolean_expr_depth(right, depth + 1)
                    && self.is_boolean_expr_depth(left, depth + 1)
            }
            ExprKind::Conditional {
                consequent,
                alternate,
                ..
            } => {
                self.is_boolean_expr_depth(consequent, depth + 1)
                    && self.is_boolean_expr_depth(alternate, depth + 1)
            }
            _ => false,
        }
    }

    /// Keeps long logical chains on the iterative path so recursive lowering stays bounded.
    /// Marked size-optimized so `chain_length` is not duplicated into a large wrapper.
    #[optimize(size)]
    pub(crate) fn can_branch_logical(&self, id: ExprId) -> bool {
        self.chain_length(id, super::chains::ChainLink::Logical) <= CHAIN_LOOP_THRESHOLD
    }

    /// Materializes a boolean `truth` or `!truth` from a branch without computing intermediate
    /// booleans or `Not` instructions for logical chains.
    #[optimize(size)]
    pub(crate) fn emit_branch_bool(
        &mut self,
        expr: ExprId,
        dst: u8,
        when: bool,
        truth: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let hit = self.new_label();
        let end = self.new_label();
        let hit_val = when == truth;
        self.emit_branch(expr, hit, when, span)?;
        self.emit_bool(!hit_val, dst, span);
        self.emit_jmp_label(end, span);
        self.bind_label(hit);
        self.emit_bool(hit_val, dst, span);
        self.bind_label(end);
        Ok(())
    }

    /// Lowers `return left || right` and `return left && right` with a boolean `left` directly
    /// into compare-and-jump branches and dedicated `Return` leaves without a join jump.
    #[optimize(size)]
    pub(crate) fn compile_return_logical(
        &mut self,
        op: LogicalOp,
        left: ExprId,
        right: ExprId,
        span: Span,
        depth: u8,
    ) -> Result<(), JsError> {
        let decided = op == LogicalOp::Or;
        let short = self.new_label();
        self.emit_branch(left, short, decided, span)?;
        if self.is_boolean_expr(right) {
            self.emit_branch(right, short, decided, span)?;
            self.emit_return_bool(!decided, span)?;
        } else {
            self.compile_return_conditional(right, span, depth + 1)?;
        }
        self.bind_label(short);
        self.emit_return_bool(decided, span)
    }

    #[optimize(size)]
    fn emit_return_bool(&mut self, value: bool, span: Span) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let dst = self.alloc_temp(span)?;
        self.emit_bool(value, dst, span);
        self.emit_abx(Opcode::Return, dst, 0, span);
        self.free_temps(mark);
        Ok(())
    }
}

/// Swaps operand order for a left-side primitive integer constant without negating NaN.
/// `StrictEq` is already handled by `emit_constant_test`, and unsigned tests stay as-is.
fn flip_compare_test(test: CompareTest) -> Option<CompareTest> {
    Some(match test {
        CompareTest::Lt => CompareTest::Gt,
        CompareTest::Le => CompareTest::Ge,
        CompareTest::Gt => CompareTest::Lt,
        CompareTest::Ge => CompareTest::Le,
        CompareTest::LooseEq => CompareTest::LooseEq,
        _ => return None,
    })
}
