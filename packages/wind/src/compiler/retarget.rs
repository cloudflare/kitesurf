// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Retargeting the final instruction of an assignment into its destination register.

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::{Compiler, FuncCtx};
use crate::compiler::expr::{TargetUse, unwrap_paren};
use crate::compiler::scope::Resolved;
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::{AssignOp, BinaryOp, ExprId, ExprKind, LogicalOp, MemberProp};
use crate::value::ChunkId;

impl FuncCtx {
    /// The code of the closure that the last instruction puts into `dst`.
    pub(crate) fn last_closure(&self, dst: u8) -> Option<ChunkId> {
        let end = self.code.len();
        let pc = self.last_op.filter(|pc| pc + 2 == end)?;
        let word = encode_abx(Opcode::Ext, ExtOp::NewClosure as u8, u16::from(dst));
        let child = self.code[pc + 1] as u16;
        let child = self.child_chunks.get(usize::from(child)).copied();
        child.filter(|_| self.code[pc] == word)
    }

    /// Makes the last instruction write `to` instead of the temp `from`.
    /// Returns false when the caller must emit a `Mov`.
    #[optimize(size)]
    pub(crate) fn retarget_last(&mut self, start: usize, from: u8, to: u8) -> bool {
        let end = self.code.len();
        if self.last_label == Some(end) {
            return false;
        }
        let Some(pc) = self.last_op else {
            return false;
        };
        if pc < start {
            return false;
        }
        let Some(&word) = self.code.get(pc) else {
            return false;
        };
        let op = decode_op(word);
        let width = crate::compiler::bytecode::decode::instruction_words(word);
        if pc + width != end {
            return false;
        }
        if op == Opcode::Ext {
            let ext = decode_a(word);
            let low = (ExtOp::Pow as u8..=ExtOp::Pos as u8).contains(&ext);
            let high = (ExtOp::Eq as u8..=ExtOp::InstanceOf as u8).contains(&ext);
            let extra = ext == ExtOp::MulMod as u8
                || ext == ExtOp::NewArray as u8
                || ext == ExtOp::NewConstArray as u8
                || ext == ExtOp::NewClosure as u8;
            if !(low || high || extra) || decode_bx(word) != u16::from(from) {
                return false;
            }
            self.code[pc] = encode_abx(Opcode::Ext, ext, u16::from(to));
            return true;
        }
        let numeric = op as u8;
        let sub_imm = op == Opcode::UpdateNumeric
            && (decode_imm8(word).unsigned_abs() >= 2
                || (decode_imm8(word) != 0 && decode_b(word) != to));
        let allowed = numeric <= Opcode::Le as u8
            || matches!(
                op,
                Opcode::GetPropIc
                    | Opcode::GetElem
                    | Opcode::GetGlobalIc
                    | Opcode::GetUpval
                    | Opcode::NewObject
                    | Opcode::GetElemAt
                    | Opcode::AddWrap
            )
            || (Opcode::BitAndImm as u8..=Opcode::BinaryConst as u8).contains(&numeric)
            || sub_imm;
        if !allowed || decode_a(word) != from {
            return false;
        }
        self.code[pc] = (word & !0xFF00) | (u32::from(to) << 8);
        true
    }
}

impl Compiler<'_> {
    /// Assigns `value` to the live local `reg`, which keeps its old value until the end.
    #[optimize(size)]
    pub(crate) fn compile_local_store(
        &mut self,
        value: ExprId,
        reg: u8,
        name: Option<Atom>,
        span: Span,
    ) -> Result<(), JsError> {
        let _guard = crate::nesting::guard()?;
        let arena = self.arena;
        match arena.expr(unwrap_paren(arena, value)).kind {
            // Each arm writes `reg` last, so neither needs a Mov after the join.
            ExprKind::Conditional { .. } => {
                return self.compile_local_store_conditional_chain(value, reg, span);
            }
            ExprKind::Assign {
                op: AssignOp::Assign,
                target,
                value: stored,
            } if self.locals_are_private()
                && !self.in_try_statement()
                && self.is_plain_member(target) =>
            {
                let inner = arena.expr(unwrap_paren(arena, value)).span;
                return self.compile_shared_store((target, stored), reg, inner);
            }
            ExprKind::Logical {
                op: op @ (LogicalOp::And | LogicalOp::Or),
                left,
                right,
            } if crate::compiler::expr::is_boolean_expr(arena, left)
                && crate::compiler::expr::is_boolean_expr(arena, right) =>
            {
                return self.emit_logical(reg, op, left, right, span);
            }
            // The right side cannot read `reg` or throw, so the early write is unobservable.
            ExprKind::Logical { op, left, right } if self.is_inert_leaf(right, reg)? => {
                if matches!(
                    arena.expr(unwrap_paren(arena, left)).kind,
                    ExprKind::Logical { .. }
                ) {
                    return self.compile_local_store_logical_chain(op, left, right, reg, span);
                }
                let end_label = self.new_label();
                self.compile_local_store(left, reg, None, span)?;
                self.emit_logical_jump(op, reg, end_label, span);
                self.compile_expr_to(right, reg)?;
                self.bind_label(end_label);
                return Ok(());
            }
            _ => {}
        }
        let mark = self.temp_mark();
        let tmp = self.alloc_temp(span)?;
        let start = self.ctx().code.len();
        self.compile_named_initializer(value, tmp, name, span)?;
        if !self.ctx_mut().retarget_last(start, tmp, reg) {
            self.emit_mov(reg, tmp, span);
        }
        self.free_temps(mark);
        Ok(())
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn compile_local_store_logical_chain(
        &mut self,
        op: LogicalOp,
        left: ExprId,
        right: ExprId,
        reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        let mut steps: SmallVec<[(LogicalOp, ExprId, usize); 8]> = SmallVec::new();
        steps.push((op, right, self.new_label()));
        let mut cur = left;
        while let ExprKind::Logical { op, left, right } = arena.expr(unwrap_paren(arena, cur)).kind
            && self.is_inert_leaf(right, reg)?
        {
            steps.push((op, right, self.new_label()));
            cur = left;
        }
        self.compile_local_store(cur, reg, None, span)?;
        for (op, right, label) in steps.into_iter().rev() {
            self.emit_logical_jump(op, reg, label, span);
            self.compile_expr_to(right, reg)?;
            self.bind_label(label);
        }
        Ok(())
    }

    fn compile_local_store_conditional_chain(
        &mut self,
        mut value: ExprId,
        reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        let mut ends: SmallVec<[usize; 4]> = SmallVec::new();
        loop {
            let ExprKind::Conditional {
                test,
                consequent,
                alternate,
            } = arena.expr(unwrap_paren(arena, value)).kind
            else {
                self.compile_local_store(value, reg, None, span)?;
                break;
            };
            let else_label = self.new_label();
            let end_label = self.new_label();
            self.emit_branch_false(test, else_label, span)?;
            self.compile_local_store(consequent, reg, None, span)?;
            self.emit_jmp_label(end_label, span);
            self.bind_label(else_label);
            ends.push(end_label);
            value = alternate;
        }
        for end in ends.into_iter().rev() {
            self.bind_label(end);
        }
        Ok(())
    }

    /// Compiles `target op= value` for the local in `reg`, reading it before `value` changes it.
    pub(crate) fn compile_local_compound(
        &mut self,
        (target, reg): (ExprId, u8),
        op: BinaryOp,
        value: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let mut left = reg;
        if self.may_change_local(target, value)? {
            left = self.alloc_temp(span)?;
            self.emit_mov(left, reg, span);
        }
        self.emit_binary_value(reg, op, left, value, span)?;
        self.free_temps(mark);
        Ok(())
    }

    /// Compiles `local = o[k] = value` so that the value goes straight to the local. The write to
    /// the object can fail or run code, but neither shows what a private local holds.
    fn compile_shared_store(
        &mut self,
        (target, value): (ExprId, ExprId),
        reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let lv = self.prepare_lvalue(target, span, TargetUse::Store(value))?;
        if lv.names_register(reg) {
            let tmp = self.alloc_temp(span)?;
            self.compile_expr_to(value, tmp)?;
            self.store_lvalue(&lv, tmp, span)?;
            self.emit_mov(reg, tmp, span);
        } else {
            self.compile_local_store(value, reg, None, span)?;
            self.store_lvalue(&lv, reg, span)?;
        }
        self.free_temps(mark);
        Ok(())
    }

    fn is_plain_member(&self, target: ExprId) -> bool {
        let ExprKind::Member {
            object, property, ..
        } = self.arena.expr(unwrap_paren(self.arena, target)).kind
        else {
            return false;
        };
        !matches!(property, MemberProp::Private(_))
            && !matches!(self.arena.expr(object).kind, ExprKind::Super)
    }

    fn is_inert_leaf(&mut self, value: ExprId, reg: u8) -> Result<bool, JsError> {
        let node = self.arena.expr(unwrap_paren(self.arena, value));
        Ok(match node.kind {
            ExprKind::Number(_) | ExprKind::String(_) | ExprKind::Boolean(_) | ExprKind::Null => {
                true
            }
            ExprKind::Identifier(atom) => match self.resolve_name(atom)? {
                Resolved::Local {
                    reg: source,
                    init_pos,
                    needs_tdz,
                    ..
                } => source != reg && !(needs_tdz && node.span.start < init_pos),
                _ => false,
            },
            _ => false,
        })
    }
}
