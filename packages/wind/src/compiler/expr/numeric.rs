// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shorter code for numbers: indices that the element instruction computes itself, sums that are
//! cut to 32 bits, constants that need no register, and conversions that change nothing.

use super::{LValue, binary_const_op, unwrap_paren};
use crate::compiler::bytecode::{CompareTest, ElemIndex, ExtOp, Opcode, WrapOperand};
use crate::compiler::emit::Compiler;
use crate::compiler::analyze::value_facts::Kind;
use crate::compiler::scope::{Resolved, expr_references_any};
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::*;
use crate::tuning;
use crate::value::Value;

/// A key split into the expression that is evaluated and what the instruction does with it.
/// `None` means that the key is used as it is.
type SplitKey = Option<(ExprId, ElemIndex)>;

/// What happens between evaluating the parts of an assignment target and writing to it.
#[derive(Clone, Copy)]
pub(crate) enum TargetUse {
    /// Something the caller does not describe, so every part needs a register of its own.
    /// Destructuring is one example.
    Unknown,
    /// Only this value is computed.
    Store(ExprId),
    /// The target is read, and then this value is computed. Without one it is `ExprId::NONE`.
    /// Only a function with private locals may say so, because reading can run a getter.
    Update(ExprId),
}

impl TargetUse {
    pub(crate) fn value(self) -> Option<ExprId> {
        match self {
            Self::Unknown => None,
            Self::Store(value) | Self::Update(value) => Some(value),
        }
    }
}

impl LValue {
    pub(crate) fn names_register(&self, reg: u8) -> bool {
        match *self {
            Self::Prop { obj, .. } | Self::Private { obj, .. } => obj == reg,
            Self::Elem { obj, key } | Self::ElemAt { obj, key, .. } => obj == reg || key == reg,
            _ => false,
        }
    }
}

impl Compiler<'_> {
    pub(crate) fn update_use(&self, value: ExprId) -> TargetUse {
        match self.locals_are_private() {
            true => TargetUse::Update(value),
            false => TargetUse::Unknown,
        }
    }

    fn const_int(&mut self, expr: ExprId) -> Option<i32> {
        self.const_expr_value(expr)?.as_i32()
    }

    /// Whether `value | mask` is a local with `| 0` behind it that never changes its value.
    /// Any other operand is compiled as an expression.
    pub(super) fn is_int_already(&mut self, value: ExprId, mask: ExprId) -> bool {
        let local = unwrap_paren(self.arena, value);
        matches!(self.arena.expr(local).kind, ExprKind::Identifier(_))
            && self.const_int(mask) == Some(0)
            && self.is_known_int(local)
    }

    /// Whether `| 0` changes nothing about the value of `expr`, so that it can be left out.
    /// Reordering operands is another matter and asks for the kind directly.
    fn is_known_int(&mut self, expr: ExprId) -> bool {
        self.expr_kind(expr) == Kind::Int
    }

    /// Splits `base + 4` into `base` and the constant. A constant that does not fit stays part of
    /// the expression.
    #[optimize(size)]
    fn split_offset(&mut self, expr: ExprId) -> (ExprId, ElemIndex) {
        let expr = unwrap_paren(self.arena, expr);
        let whole = (expr, ElemIndex::default());
        let ExprKind::Binary {
            op: op @ (BinaryOp::Add | BinaryOp::Sub),
            left,
            right,
        } = self.arena.expr(expr).kind
        else {
            return whole;
        };
        let offset = self
            .const_int(right)
            .and_then(|int| i16::try_from(int).ok());
        match offset {
            None | Some(0 | i16::MIN) => whole,
            Some(offset) if op == BinaryOp::Add => (left, ElemIndex::plus(offset)),
            Some(offset) => (left, ElemIndex::minus(offset)),
        }
    }

    #[optimize(size)]
    fn split_key(&mut self, key: ExprId) -> Result<SplitKey, JsError> {
        let key = unwrap_paren(self.arena, key);
        if self.const_expr_value(key).is_some() {
            return Ok(None);
        }
        let (op, left, right) = match self.arena.expr(key).kind {
            ExprKind::Update { op, prefix, arg } => {
                let arg = unwrap_paren(self.arena, arg);
                let by = if op == UpdateOp::Increment { 1 } else { -1 };
                let local = self.writable_local(arg)?;
                return Ok(local.map(|_| (arg, ElemIndex::step(by, !prefix))));
            }
            ExprKind::Binary { op, left, right } => (op, left, right),
            _ => return Ok(None),
        };
        if matches!(op, BinaryOp::Add | BinaryOp::Sub) {
            let (base, index) = self.split_offset(key);
            return Ok((index != ElemIndex::default()).then_some((base, index)));
        }
        match (op, self.const_int(right)) {
            (BinaryOp::Shr, Some(by @ 1..=31)) => {
                let (base, index) = self.split_offset(left);
                Ok(Some((base, index.shifted(by as u8))))
            }
            (BinaryOp::BitOr, Some(0)) if self.is_known_int(left) => self.split_key(left),
            (BinaryOp::BitOr, Some(0)) => {
                let (base, index) = self.split_offset(left);
                Ok(Some((base, index.cut_to_int())))
            }
            _ => Ok(None),
        }
    }

    /// Compiles `object[key]` into `dst`, or `object[key] | 0` when `to_int` is set.
    /// `span` is that of the element, and `outer` that of the whole expression.
    pub(super) fn emit_element(
        &mut self,
        dst: u8,
        (object, key): (ExprId, ExprId),
        to_int: bool,
        span: Span,
        outer: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let obj = self.binary_left_operand(object, key, dst, span)?;
        self.emit_element_of(dst, (obj, key), to_int, span, outer)?;
        self.free_temps(mark);
        Ok(())
    }

    /// Reads an element of the object in register `obj`. The key may be evaluated into `dst` when
    /// that is another register.
    #[optimize(size)]
    pub(super) fn emit_element_of(
        &mut self,
        dst: u8,
        (obj, key): (u8, ExprId),
        to_int: bool,
        span: Span,
        outer: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let split = self.split_key(key)?;
        let (base, index) = split.unwrap_or((key, ElemIndex::default()));
        let key = if obj == dst {
            self.operand_reg(base)?.0
        } else {
            self.operand_reg_or_scratch(base, dst)?
        };
        if split.is_none() && !to_int {
            self.emit_abc(Opcode::GetElem, dst, obj, key, span);
        } else {
            let index = if to_int {
                index.cut_value_to_int()
            } else {
                index
            };
            self.emit_abc(Opcode::GetElemAt, dst, obj, key, span);
            self.emit(index.word(), outer);
        }
        self.free_temps(mark);
        Ok(())
    }

    /// Evaluates the key of an element that is written later. The store computes the index if
    /// nobody can tell that this happens after the value is evaluated.
    #[optimize(size)]
    pub(super) fn prepare_element(
        &mut self,
        obj: u8,
        key: ExprId,
        usage: TargetUse,
        span: Span,
    ) -> Result<LValue, JsError> {
        if let TargetUse::Store(value) = usage
            && let Some((base, index)) = self.split_key(key)?
            && self.index_can_wait(base, index, value)?
        {
            let local = match index.steps() || !self.may_change_local(base, value)? {
                true => self.try_direct_local(base)?,
                false => None,
            };
            let key = self.reg_or_temp(local, base, span)?;
            return Ok(LValue::ElemAt { obj, key, index });
        }
        let stays = match usage {
            TargetUse::Unknown => false,
            TargetUse::Store(value) => !self.may_change_local(key, value)?,
            // Reading converts an object to a property key and keeps the result for the write, so
            // the register must not be that of a variable.
            TargetUse::Update(value) => {
                self.expr_kind(key) <= Kind::Primitive && !self.may_change_local(key, value)?
            }
        };
        let local = match stays {
            true => self.try_direct_local(key)?,
            false => None,
        };
        let key = self.reg_or_temp(local, key, span)?;
        Ok(LValue::Elem { obj, key })
    }

    pub(super) fn reg_or_temp(
        &mut self,
        reg: Option<u8>,
        expr: ExprId,
        span: Span,
    ) -> Result<u8, JsError> {
        if let Some(reg) = reg {
            return Ok(reg);
        }
        let tmp = self.alloc_temp(span)?;
        self.compile_expr_to(expr, tmp)?;
        Ok(tmp)
    }

    #[optimize(size)]
    fn index_can_wait(
        &mut self,
        base: ExprId,
        index: ElemIndex,
        value: ExprId,
    ) -> Result<bool, JsError> {
        if index.steps() {
            let ExprKind::Identifier(atom) = self.arena.expr(base).kind else {
                return Ok(false);
            };
            if expr_references_any(self.arena, value, &[atom], self.atom_eval) {
                return Ok(false);
            }
        }
        if self.is_settled(value)? {
            return Ok(true);
        }
        // The value can run any code or throw. An index of a plain value does neither, and no
        // other code sees when a private variable steps.
        if self.expr_kind(base) > Kind::Plain {
            return Ok(false);
        }
        let hidden = self.locals_are_private() && !self.in_try_statement();
        Ok(!index.steps() || hidden || self.is_pure(value)?)
    }

    pub(super) fn emit_mul_mod(
        &mut self,
        dst: u8,
        left: ExprId,
        right: ExprId,
        span: Span,
    ) -> Result<bool, JsError> {
        if !self.locals_are_private() {
            return Ok(false);
        }
        let m_expr = unwrap_paren(self.arena, right);
        let ExprKind::Identifier(m_atom) = self.arena.expr(m_expr).kind else {
            return Ok(false);
        };
        let Resolved::Local {
            reg: m_reg,
            needs_tdz: false,
            ..
        } = self.resolve_name(m_atom)?
        else {
            return Ok(false);
        };
        if !self.local_binding(m_atom).is_none_or(|b| !b.captured) {
            return Ok(false);
        }
        if self.may_change_local(right, left)? {
            return Ok(false);
        }
        let inner = unwrap_paren(self.arena, left);
        match self.arena.expr(inner).kind {
            ExprKind::Binary {
                op: BinaryOp::Mul,
                left: lhs,
                right: rhs,
            } => {
                let mark = self.temp_mark();
                let a_reg = self.binary_left_operand(lhs, rhs, dst, span)?;
                let b_reg = self.operand_reg(rhs)?.0;
                self.emit_mul_mod_ext(dst, a_reg, b_reg, m_reg, 0, span);
                self.free_temps(mark);
                Ok(true)
            }
            ExprKind::Binary {
                op: BinaryOp::Exp,
                left: base,
                right: exp,
            } => {
                let exp = unwrap_paren(self.arena, exp);
                let ExprKind::BigInt(id) = self.arena.expr(exp).kind else {
                    return Ok(false);
                };
                if !self.arena.strings.eq_ascii(id, "2") {
                    return Ok(false);
                }
                let mark = self.temp_mark();
                let a_reg = self.operand_reg(base)?.0;
                self.emit_mul_mod_ext(dst, a_reg, a_reg, m_reg, 1, span);
                self.free_temps(mark);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn emit_mul_mod_ext(
        &mut self,
        dst: u8,
        a_reg: u8,
        b_reg: u8,
        m_reg: u8,
        flags: u8,
        span: Span,
    ) {
        let payload = u32::from(a_reg)
            | (u32::from(b_reg) << 8)
            | (u32::from(m_reg) << 16)
            | (u32::from(flags) << 24);
        self.emit_ext(ExtOp::MulMod, u16::from(dst), payload, span);
    }

    /// Compiles `value | 0` and `(a + b) & 255` when they need fewer instructions than their
    /// operators. Returns `false` if nothing was emitted.
    #[optimize(size)]
    pub(super) fn emit_cut(
        &mut self,
        dst: u8,
        (op, value, mask): (BinaryOp, ExprId, ExprId),
        span: Span,
    ) -> Result<bool, JsError> {
        if !matches!(op, BinaryOp::BitOr | BinaryOp::BitAnd) {
            return Ok(false);
        }
        let cleared = match (op, self.const_expr_value(mask)) {
            (BinaryOp::BitOr, Some(value)) if value.as_i32() == Some(0) => 0,
            (BinaryOp::BitAnd, Some(value))
                if value
                    .as_i32()
                    .is_some_and(|m| m > 0 && m & m.wrapping_add(1) == 0) =>
            {
                value.as_i32_unchecked().leading_zeros()
            }
            (BinaryOp::BitAnd, Some(value))
                if value
                    .as_f64()
                    .is_some_and(|n| crate::builtins::number_ops::to_int32(n) == -1) =>
            {
                0
            }
            _ => return Ok(false),
        };
        if cleared == 0 && self.is_known_int(value) {
            self.compile_expr_to(value, dst)?;
            return Ok(true);
        }
        let inner = unwrap_paren(self.arena, value);
        let node = self.arena.expr(inner);
        match node.kind {
            ExprKind::Member {
                object,
                property: MemberProp::Expr(key),
                optional: false,
            } if cleared == 0
                && !matches!(self.arena.expr(object).kind, ExprKind::Super)
                && !self.chain_needs_optional(inner)
                && self.indexed_arguments_reg(object).is_none() =>
            {
                self.emit_element(dst, (object, key), true, node.span, span)?;
                Ok(true)
            }
            ExprKind::Binary {
                op: op @ (BinaryOp::Add | BinaryOp::Sub),
                left,
                right,
            } if tuning::WRAPPED_SUMS && self.const_expr_value(left).is_none() => {
                let operand = WrapOperand::new(op == BinaryOp::Sub, cleared);
                self.emit_cut_sum(dst, operand, (left, right), node.span, span)
            }
            _ => Ok(false),
        }
    }

    #[optimize(size)]
    fn emit_cut_sum(
        &mut self,
        dst: u8,
        operand: WrapOperand,
        (left, right): (ExprId, ExprId),
        span: Span,
        outer: Span,
    ) -> Result<bool, JsError> {
        let constant = self.const_expr_value(right).map(|value| value.as_i32());
        let mark = self.temp_mark();
        let (reg, other, operand) = match constant {
            None => {
                let reg = self.binary_left_operand(left, right, dst, span)?;
                let other = if reg == dst {
                    self.operand_reg(right)?.0
                } else {
                    self.operand_reg_or_scratch(right, dst)?
                };
                (reg, other, operand)
            }
            Some(constant) => {
                let constant = constant.and_then(|int| i16::try_from(int).ok());
                let Some(constant) = constant.filter(|&int| int != i16::MIN) else {
                    return Ok(false);
                };
                let reg = self.binary_left_operand(left, right, dst, span)?;
                (reg, reg, operand.with_constant(constant))
            }
        };
        self.emit_abc(Opcode::AddWrap, dst, reg, other, span);
        self.emit(operand.word(), outer);
        self.free_temps(mark);
        Ok(true)
    }

    /// Lowers `lreg + imm` and `lreg - imm` to one-word immediate instructions when safe.
    /// `UpdateNumeric` with `|imm| == 1` and `dst == lreg` stays reserved for `++`/`--` on BigInts.
    pub(crate) fn emit_add_sub_imm(
        &mut self,
        dst: u8,
        op: BinaryOp,
        lreg: u8,
        value: Value,
        span: Span,
    ) -> bool {
        let Some(int) = value.as_i32() else {
            return false;
        };
        if op == BinaryOp::Add
            && let Ok(imm) = i8::try_from(int)
        {
            self.emit_abci(Opcode::AddIntImm, dst, lreg, imm, span);
            return true;
        }
        if op == BinaryOp::Sub
            && let Some(imm) = int.checked_neg().and_then(|v| i8::try_from(v).ok())
            && imm != 0
            && (imm.unsigned_abs() >= 2 || dst != lreg)
        {
            self.emit_abci(Opcode::UpdateNumeric, dst, lreg, imm, span);
            return true;
        }
        false
    }

    /// Emits `dst = left op value` for an operand that already is in a register.
    /// A constant value becomes part of the instruction.
    #[optimize(size)]
    pub(crate) fn emit_binary_value(
        &mut self,
        dst: u8,
        op: BinaryOp,
        left: u8,
        value: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        if let Some(constant) = self.const_expr_value(value)
            && self.emit_add_sub_imm(dst, op, left, constant, span)
        {
            return Ok(());
        }
        if let Some(spec) = binary_const_op(op)
            && let Some(constant) = self.const_expr_value(value)
        {
            return self.emit_binary_const(dst, spec, left, constant, false, span);
        }
        let mark = self.temp_mark();
        let right = self.operand_reg(value)?.0;
        self.emit_binary_regs(dst, op, left, right, span);
        self.free_temps(mark);
        Ok(())
    }

    /// Returns `x` for `x >>> 0`.
    /// The comparison instructions convert their operands like that themselves.
    fn unsigned_operand(&mut self, expr: ExprId) -> Option<ExprId> {
        let ExprKind::Binary {
            op: BinaryOp::Ushr,
            left,
            right,
        } = self.arena.expr(unwrap_paren(self.arena, expr)).kind
        else {
            return None;
        };
        (self.const_int(right) == Some(0)).then_some(left)
    }

    /// Turns a comparison of two `>>> 0` results, or of one with a small constant, into one that
    /// compares the operands unsigned.
    #[optimize(size)]
    pub(super) fn unsigned_test(
        &mut self,
        test: CompareTest,
        (left, right): (ExprId, ExprId),
    ) -> Result<Option<(CompareTest, ExprId, ExprId)>, JsError> {
        let Some(unsigned) = test.unsigned().filter(|_| tuning::COMPARISONS) else {
            return Ok(None);
        };
        let Some(first) = self.unsigned_operand(left) else {
            return Ok(None);
        };
        if self
            .const_int(right)
            .is_some_and(|int| (0..=0xFFFF).contains(&int))
        {
            return Ok(Some((unsigned, first, right)));
        }
        let Some(second) = self.unsigned_operand(right) else {
            return Ok(None);
        };
        // The first operand is now converted after the second one is evaluated.
        let unseen = self.expr_kind(first) <= Kind::Plain || self.is_settled(second)?;
        Ok(unseen.then_some((unsigned, first, second)))
    }
}
