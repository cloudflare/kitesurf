// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pratt expression parser that emits register bytecode directly.

use smallvec::smallvec;

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::case_table::strict_key;
use crate::compiler::emit::FixupKind;
use crate::compiler::expr::branches::type_operand;
use crate::compiler::scope::Resolved;
use crate::error::Span;
use crate::value::Value;

use super::lexer::{P, Tk};
use super::operand_scan::Operand;
use super::ops::{
    CV, Op, binary_const_op, binary_const_sub, cv_value, fold_binary, fold_unary, folded_i8,
    imm_opcode, is_assign_token, op_from_token, paren_arrow_possible,
};
use super::{R, SinglePass};

/// The precedence of `&&`, the highest that cannot be an operand of `??`.
const OR_AND_PREC: u8 = 3;

/// Expression value descriptor; composite values live in registers.
#[derive(Clone, Debug)]
pub(super) enum Ev {
    Const(CV),
    This,
    Local {
        reg: u8,
        captured: bool,
    },
    LocalValue(u8),
    Temp(u8),
    Upval(u16),
    Global(Atom),
    Prop {
        obj: u8,
        slot: Option<u8>,
        atom: Atom,
        span: Span,
    },
    Elem {
        obj: u8,
        key: u8,
        span: Span,
    },
    PostUpdate {
        reg: u8,
        imm: i8,
        span: Span,
    },
}

impl SinglePass<'_> {
    pub(super) fn parse_expr_to(&mut self, dst: Option<u8>) -> R<()> {
        let mark = self.temp_mark();
        let prev_dst = self.pending_dst;
        if dst.is_some() {
            self.pending_dst = dst;
        }
        let outcome = loop {
            let ev = match self.parse_assignment() {
                Ok(ev) => ev,
                Err(e) => break Err(e),
            };
            if self.cond_jumped {
                break Ok(());
            }
            if self.at_p(P::Comma) {
                let span = self.cur_span();
                if let Err(e) = self.bump() {
                    break Err(e);
                }
                if let Err(e) = self.finish(ev, None, span) {
                    break Err(e);
                }
                continue;
            }
            break self.finish(ev, dst, Span::default());
        };
        self.pending_dst = prev_dst;
        self.free_temps(mark);
        outcome
    }

    pub(super) fn parse_value_into(&mut self, dst: u8) -> R<()> {
        let mark = self.temp_mark();
        let result = self.parse_expr_to(Some(dst));
        self.free_temps(mark);
        result
    }

    pub(super) fn parse_branch_false(&mut self, label: usize) -> R<()> {
        if self.at_p(P::Not) {
            let span = self.cur_span();
            self.bump()?;
            let (operand, _) = self.parse_unary()?;
            if matches!(self.cur.kind, Tk::Punct(P::RParen | P::Semicolon)) {
                let reg = self.value_reg(operand, span)?;
                self.emit_jmp_if_true_label(reg, label, span);
                return Ok(());
            }
            let neg = if let Ev::Const(cv) = &operand
                && let Some(folded) = fold_unary(P::Not, cv)
            {
                Ev::Const(folded)
            } else {
                let reg = self.value_reg(operand, span)?;
                let res = match self.scratch_dst() {
                    Some(d) => d,
                    None => self.alloc_temp()?,
                };
                self.emit_abx(Opcode::Not, res, u16::from(reg), span);
                Ev::Temp(res)
            };
            let ev = self.parse_binary(neg, true, 0, None, None)?;
            if self.at_p(P::Question) {
                return Err(());
            }
            let reg = self.value_reg(ev, span)?;
            self.emit_jmp_if_false_label(reg, label, span);
            return Ok(());
        }
        let mark = self.temp_mark();
        let tmp = self.alloc_temp()?;
        self.cond_target = Some(label);
        self.cond_top = true;
        self.cond_jumped = false;
        let result = self.parse_expr_to(Some(tmp));
        let jumped = self.cond_jumped;
        self.cond_target = None;
        self.cond_top = false;
        self.cond_jumped = false;
        result?;
        if !jumped {
            self.emit_jmp_if_false_label(tmp, label, self.cur_span());
        }
        self.free_temps(mark);
        Ok(())
    }

    pub(super) fn parse_assignment_into(&mut self, dst: u8) -> R<()> {
        let mark = self.temp_mark();
        let prev_dst = self.pending_dst;
        self.pending_dst = Some(dst);
        let result = self
            .parse_assignment()
            .and_then(|ev| self.finish(ev, Some(dst), self.cur_span()));
        self.pending_dst = prev_dst;
        self.free_temps(mark);
        result
    }

    pub(super) fn parse_assignment_collect(&mut self, dst: u8, fresh: bool) -> R<Option<CV>> {
        let mark = self.temp_mark();
        let prev_dst = self.pending_dst;
        let prev_fresh = self.fresh_dst;
        self.pending_dst = Some(dst);
        if fresh {
            self.fresh_dst = Some(dst);
        }
        let outcome = self.parse_assignment().and_then(|ev| {
            let cv = match &ev {
                Ev::Const(cv @ (CV::Num(_) | CV::Bool(_) | CV::Null)) => Some(cv.clone()),
                _ => None,
            };
            self.finish(ev, Some(dst), self.cur_span())?;
            Ok(cv)
        });
        self.pending_dst = prev_dst;
        self.fresh_dst = prev_fresh;
        self.free_temps(mark);
        outcome
    }

    pub(super) fn parse_assignment_into_fresh(&mut self, dst: u8) -> R<()> {
        let prev_fresh = self.fresh_dst;
        self.fresh_dst = Some(dst);
        let result = self.parse_assignment_into(dst);
        self.fresh_dst = prev_fresh;
        result
    }

    pub(super) fn scratch_dst(&self) -> Option<u8> {
        match self.pending_dst {
            Some(d) if d >= self.ctx().locals_next as u8 || self.fresh_dst == Some(d) => Some(d),
            _ => None,
        }
    }

    pub(super) fn reuse_dst_window(&mut self) -> R<u8> {
        if let Some(d) = self.scratch_dst() {
            let next = self.ctx().locals_next + self.ctx().temp_live;
            if u16::from(d) + 1 == next {
                return Ok(d);
            }
        }
        self.alloc_temp()
    }

    pub(super) fn parse_assignment(&mut self) -> R<Ev> {
        self.enter_depth()?;
        let (name, start) = (self.infer_name.take(), self.cur.start);
        let result = self.parse_assignment_inner();
        self.leave_depth();
        let ev = result?;
        // Only a value that is nothing but an anonymous function takes the binding's name,
        // so the last closure, widened by its parentheses, must span the whole expression.
        if let Some(name) = name
            && let Ev::Temp(reg) = ev
            && self.last_closure == Some((start, self.cur.start))
        {
            self.emit_define_function_name(reg, name, Span::new(start, self.cur.start))?;
        }
        Ok(ev)
    }

    fn parse_assignment_inner(&mut self) -> R<Ev> {
        let store = self.store_dst.take();
        let fuse = if self.cond_top {
            self.cond_top = false;
            self.cond_target
        } else {
            None
        };
        if self.at_p(P::LParen) && paren_arrow_possible(self.lex.bytes, self.cur.start as usize) {
            let start = self.cur_span();
            let cp = self.checkpoint();
            match self.try_parse_arrow_params()? {
                Some(params) => {
                    if self.at_p(P::Arrow) && !self.cur.line_before {
                        return self.parse_arrow_with_params(params, start);
                    }
                    self.restore(cp);
                }
                None => self.restore(cp),
            }
        }
        if matches!(self.cur.kind, Tk::Ident(_)) {
            let bytes = self.lex.bytes;
            let mut i = self.cur.end as usize;
            let mut arrow = false;
            while let Some(&c) = bytes.get(i) {
                match c {
                    b' ' | b'\t' | 0x0B | 0x0C => i += 1,
                    b'=' => {
                        arrow = bytes.get(i + 1) == Some(&b'>');
                        break;
                    }
                    _ => break,
                }
            }
            if arrow {
                let (atom, span) = self.expect_ident()?;
                return self.parse_arrow_with_params(smallvec![atom], span);
            }
        }
        let target = self.ident_atom();
        let (left, left_is_unary) = self.parse_unary()?;
        if let Tk::Punct(p) = self.cur.kind
            && is_assign_token(p)
        {
            let span = self.cur_span();
            self.bump()?;
            if p == P::Assign && matches!(left, Ev::Local { .. } | Ev::Upval(_) | Ev::Global(_)) {
                self.infer_name = target;
            }
            return self.emit_assign(left, p, span);
        }
        let mut ev = self.parse_binary(left, left_is_unary, 0, fuse, store)?;
        if self.cond_jumped {
            return Ok(ev);
        }
        if self.at_p(P::Question) {
            let span = self.cur_span();
            self.bump()?;
            let (else_label, end_label) = match self.ternary_labels.take() {
                Some(labels) => labels,
                None => {
                    let else_label = self.new_label();
                    let end_label = self.new_label();
                    self.emit_branch_false_ev(ev, else_label, span)?;
                    (else_label, end_label)
                }
            };
            if let Some(reg) = store {
                self.store_dst = Some(reg);
                let cons = self.parse_assignment()?;
                self.store_local(cons, reg, span)?;
                self.expect_p(P::Colon)?;
                self.emit_jmp_label(end_label, span);
                self.bind_label(else_label);
                self.store_dst = Some(reg);
                let alt = self.parse_assignment()?;
                self.store_local(alt, reg, span)?;
                self.bind_label(end_label);
                return Ok(Ev::LocalValue(reg));
            }
            let res = match self.pending_dst {
                Some(d) => d,
                None => self.alloc_temp()?,
            };
            let prev = self.pending_dst;
            self.pending_dst = Some(res);
            let cons = self.parse_assignment()?;
            self.finish(cons, Some(res), span)?;
            self.expect_p(P::Colon)?;
            self.emit_jmp_label(end_label, span);
            self.bind_label(else_label);
            let alt = self.parse_assignment()?;
            self.finish(alt, Some(res), span)?;
            self.bind_label(end_label);
            self.pending_dst = prev;
            ev = Ev::Temp(res);
        }
        Ok(ev)
    }

    fn emit_logical_jump(&mut self, op: Op, reg: u8, end: usize, span: Span) {
        match op {
            Op::And => self.emit_jmp_if_false_label(reg, end, span),
            Op::Or => self.emit_jmp_if_true_label(reg, end, span),
            _ => self.emit_ext_nullish_jump(ExtOp::JmpIfNotNullish, reg, end, span),
        }
    }

    fn parse_binary(
        &mut self,
        mut left: Ev,
        mut left_is_unary: bool,
        min_prec: u8,
        fuse: Option<usize>,
        store: Option<u8>,
    ) -> R<Ev> {
        let mut logical = None;
        while let Tk::Punct(p) = self.cur.kind {
            let Some((prec, op)) = op_from_token(p) else {
                break;
            };
            if prec < min_prec {
                break;
            }
            if op == Op::Exp && left_is_unary {
                return Err(());
            }
            let span = self.cur_span();
            self.bump()?;
            if matches!(op, Op::And | Op::Or | Op::Nullish) {
                // Mixing `??` with `&&` or `||` needs parentheses.
                let nullish = op == Op::Nullish;
                if logical
                    .replace(nullish)
                    .is_some_and(|before| before != nullish)
                {
                    return Err(());
                }
                let rhs_prec = if nullish { OR_AND_PREC } else { prec };
                if let Some(reg) = store
                    && self.rhs_inert_leaf(reg)?
                {
                    let end = self.new_label();
                    self.store_local(left, reg, span)?;
                    self.emit_logical_jump(op, reg, end, span);
                    let (rhs, _) = self.parse_unary()?;
                    self.load_to(rhs, reg, span)?;
                    self.bind_label(end);
                    return Ok(Ev::LocalValue(reg));
                }
                let res = match self.pending_dst {
                    Some(d) => d,
                    None => self.alloc_temp()?,
                };
                self.finish(left, Some(res), span)?;
                let end = self.new_label();
                self.emit_logical_jump(op, res, end, span);
                let saved_dst = self.pending_dst;
                self.pending_dst = Some(res);
                let rhs = (|| -> R<Ev> {
                    let (rhs, rhs_is_unary) = self.parse_unary()?;
                    if let Tk::Punct(next_p) = self.cur.kind
                        && let Some((next_prec, _)) = op_from_token(next_p)
                        && next_prec > rhs_prec
                    {
                        self.parse_binary(rhs, rhs_is_unary, rhs_prec + 1, None, None)
                    } else {
                        Ok(rhs)
                    }
                })();
                self.pending_dst = saved_dst;
                let rhs = rhs?;
                self.finish(rhs, Some(res), span)?;
                self.bind_label(end);
                left = Ev::Temp(res);
                left_is_unary = false;
                continue;
            }
            let pinned = self.pin_left(left, span)?;
            let saved_dst = self.pending_dst;
            self.pending_dst = None;
            let right_prec = if op == Op::Exp { prec } else { prec + 1 };
            let rhs = (|| -> R<Ev> {
                let (rhs, rhs_is_unary) = self.parse_unary()?;
                if let Tk::Punct(next_p) = self.cur.kind
                    && let Some((next_prec, _)) = op_from_token(next_p)
                    && next_prec >= right_prec
                {
                    self.parse_binary(rhs, rhs_is_unary, right_prec, None, None)
                } else {
                    Ok(rhs)
                }
            })();
            self.pending_dst = saved_dst;
            let rhs = rhs?;
            if let Some(label) = fuse
                && min_prec == 0
                && matches!(self.cur.kind, Tk::Punct(P::RParen | P::Semicolon))
                && self.fuses(&pinned, op, &rhs)
            {
                self.emit_condition(pinned, op, rhs, label, span)?;
                self.cond_jumped = true;
                return Ok(Ev::Const(CV::Undef));
            }
            if min_prec == 0
                && matches!(self.cur.kind, Tk::Punct(P::Question))
                && self.fuses(&pinned, op, &rhs)
            {
                let else_label = self.new_label();
                let end_label = self.new_label();
                self.emit_condition(pinned, op, rhs, else_label, span)?;
                self.ternary_labels = Some((else_label, end_label));
                return Ok(Ev::Const(CV::Undef));
            }
            let op_dst = if min_prec == 0
                && matches!(
                    self.cur.kind,
                    Tk::Eof
                        | Tk::Punct(
                            P::Comma
                                | P::Semicolon
                                | P::RParen
                                | P::RBrace
                                | P::RBracket
                                | P::Colon
                                | P::OrOr
                                | P::AndAnd
                                | P::QuestionQuestion
                        )
                ) {
                self.pending_dst
            } else {
                None
            };
            left = self.combine(pinned, op, rhs, span, op_dst)?;
            left_is_unary = false;
        }
        Ok(left)
    }

    fn pin_left(&mut self, ev: Ev, span: Span) -> R<Ev> {
        match ev {
            Ev::Const(cv) => Ok(Ev::Const(cv)),
            Ev::Temp(r) => Ok(Ev::Temp(r)),
            Ev::Local { reg, captured }
                if !self.next_may_change(reg, captured, Operand::Binary) =>
            {
                Ok(ev)
            }
            Ev::Local { reg, .. } | Ev::LocalValue(reg) => {
                let tmp = self.alloc_temp()?;
                self.emit_mov(tmp, reg, span);
                Ok(Ev::Temp(tmp))
            }
            Ev::PostUpdate { reg, imm, span: u } => {
                let tmp = self.alloc_temp()?;
                self.emit_post_update(tmp, reg, imm, u);
                Ok(Ev::Temp(tmp))
            }
            other => {
                let tmp = self.alloc_temp()?;
                self.load_to(other, tmp, span)?;
                Ok(Ev::Temp(tmp))
            }
        }
    }

    fn combine(&mut self, left: Ev, op: Op, right: Ev, span: Span, dst: Option<u8>) -> R<Ev> {
        if let (Ev::Const(a), Ev::Const(b)) = (&left, &right)
            && let Some(cv) = fold_binary(op, a, b)
        {
            return Ok(Ev::Const(cv));
        }
        if op == Op::Add
            && !matches!(left, Ev::Const(_))
            && let Ev::Const(cv) = &right
            && let Some(imm) = folded_i8(cv)
        {
            let lreg = self.value_reg(left, span)?;
            let res = match dst {
                Some(res) => res,
                None => self.alloc_temp()?,
            };
            self.emit_abci(Opcode::AddIntImm, res, lreg, imm, span);
            return Ok(Ev::Temp(res));
        }
        if let Some(spec) = binary_const_op(op) {
            if let Ev::Const(cv) = &right
                && let Some(value) = cv_value(cv)
            {
                let lreg = self.value_reg(left, span)?;
                return self.emit_binary_const_fused(spec, lreg, value, false, span, dst);
            }
            if let Ev::Const(cv) = &left
                && let Some(value) = cv_value(cv)
            {
                let rreg = self.value_reg(right, span)?;
                return self.emit_binary_const_fused(spec, rreg, value, true, span, dst);
            }
        }
        let lreg = self.value_reg(left, span)?;
        let rreg = self.value_reg(right, span)?;
        let res = match dst {
            Some(res) => res,
            None => self.alloc_temp()?,
        };
        self.emit_binary_regs(res, op, lreg, rreg, span)?;
        Ok(Ev::Temp(res))
    }

    /// Whether one instruction can compare these and jump when the result is false.
    fn fuses(&self, left: &Ev, op: Op, right: &Ev) -> bool {
        let constant = matches!(left, Ev::Const(_)) && matches!(right, Ev::Const(_));
        (matches!(op, Op::Lt | Op::Le | Op::StrictEq) && !constant)
            || self.typeof_test(left, op, right).is_some()
    }

    /// Recognizes `typeof x === "name"`, and returns the operand for that type and the result
    /// of the test that makes the condition false.
    fn typeof_test(&self, left: &Ev, op: Op, right: &Ev) -> Option<(u16, bool)> {
        let when = match op {
            Op::StrictEq | Op::Eq => false,
            Op::StrictNeq | Op::Neq => true,
            _ => return None,
        };
        let (Ev::Temp(dst), Ev::Const(CV::Str(name))) = (left, right) else {
            return None;
        };
        let known = self.ctx().ends_with_typeof(*dst);
        Some((type_operand(name).filter(|_| known)?, when))
    }

    /// Jumps to `label` when the comparison is false. Nothing else may need `left` afterwards.
    fn emit_condition(&mut self, left: Ev, op: Op, right: Ev, label: usize, span: Span) -> R<()> {
        let Some((prim, when)) = self.typeof_test(&left, op, &right) else {
            return self.emit_fused_compare(left, op, right, label, span);
        };
        let reg = self.ctx_mut().take_typeof().ok_or(())?;
        let pc = self.ctx().code.len();
        self.emit_abx(Opcode::CmpPrimJmp, reg, prim, span);
        self.emit(if when { JUMP_WHEN_TRUE } else { 0 }, span);
        self.add_fixup(pc, label, FixupKind::ExtRel24);
        Ok(())
    }

    pub(super) fn emit_fused_compare(
        &mut self,
        left: Ev,
        op: Op,
        right: Ev,
        label: usize,
        span: Span,
    ) -> R<()> {
        let (left, right) = match (left, right) {
            (constant @ Ev::Const(_), value) if op == Op::StrictEq => (value, constant),
            operands => operands,
        };
        let lreg = self.value_reg(left, span)?;
        if op == Op::StrictEq
            && let Some(constant) = self.strict_constant(&right)
            && self
                .ctx_mut()
                .emit_constant_jump(lreg, constant, label, false, span)
        {
            return Ok(());
        }
        let fused = match op {
            Op::Lt => Opcode::LtJmpFalse,
            Op::Le => Opcode::LeJmpFalse,
            _ => Opcode::EqJmpFalse,
        };
        let imm = match &right {
            Ev::Const(CV::Num(n)) if n.fract() == 0.0 && *n >= 0.0 && *n <= 65535.0 => {
                Some(*n as u16)
            }
            _ => None,
        };
        if let Some(imm) = imm {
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
            let rreg = self.value_reg(right, span)?;
            let pc = self.ctx().code.len();
            self.emit_abci(fused, lreg, rreg, 0, span);
            self.add_fixup(
                pc,
                label,
                FixupKind::Fused {
                    op: fused,
                    a: lreg,
                    b: rreg,
                },
            );
        }
        Ok(())
    }

    /// Returns a constant operand in the form that all equal numbers share. NaN is not one,
    /// because no value is equal to it.
    pub(super) fn strict_constant(&mut self, ev: &Ev) -> Option<Value> {
        match ev {
            Ev::Const(CV::Str(units)) => Some(self.string_const_value(units)),
            Ev::Const(cv) => cv_value(cv).and_then(strict_key),
            _ => None,
        }
    }

    pub(super) fn emit_binary_const_fused(
        &mut self,
        spec: BinaryConstOp,
        reg: u8,
        value: crate::value::Value,
        const_left: bool,
        span: Span,
        dst: Option<u8>,
    ) -> R<Ev> {
        let res = match dst {
            Some(res) => res,
            None => self.alloc_temp()?,
        };
        if !const_left
            && let Some(op) = imm_opcode(spec)
            && value.is_i32()
            && (0..=255).contains(&value.as_i32_unchecked())
        {
            self.emit_abc(op, res, reg, value.as_i32_unchecked() as u8, span);
            return Ok(Ev::Temp(res));
        }
        let idx = self.intern_const(value)?;
        let sub = binary_const_sub(spec, const_left);
        self.emit_abc(Opcode::BinaryConst, res, reg, sub, span);
        self.emit(u32::from(idx), span);
        Ok(Ev::Temp(res))
    }

    pub(super) fn emit_binary_regs(
        &mut self,
        dst: u8,
        op: Op,
        left: u8,
        right: u8,
        span: Span,
    ) -> R<()> {
        let opcode = match op {
            Op::Add => Some(Opcode::Add),
            Op::Sub => Some(Opcode::Sub),
            Op::Mul => Some(Opcode::Mul),
            Op::Div => Some(Opcode::Div),
            Op::Mod => Some(Opcode::Mod),
            Op::Shl => Some(Opcode::Shl),
            Op::Shr => Some(Opcode::Shr),
            Op::Ushr => Some(Opcode::Ushr),
            Op::BitAnd => Some(Opcode::BitAnd),
            Op::BitOr => Some(Opcode::BitOr),
            Op::BitXor => Some(Opcode::BitXor),
            Op::StrictEq => Some(Opcode::StrictEq),
            Op::Lt => Some(Opcode::Lt),
            Op::Le => Some(Opcode::Le),
            _ => None,
        };
        if let Some(code) = opcode {
            self.emit_abc(code, dst, left, right, span);
            return Ok(());
        }
        let ext = match op {
            Op::Exp => ExtOp::Pow,
            Op::Eq => ExtOp::Eq,
            Op::Neq => ExtOp::NotEq,
            Op::StrictNeq => ExtOp::StrictNotEq,
            Op::Gt => ExtOp::Gt,
            Op::Ge => ExtOp::Ge,
            _ => return Err(()),
        };
        let payload = u32::from(left) | (u32::from(right) << 8);
        self.emit_ext(ext, u16::from(dst), payload, span);
        Ok(())
    }

    pub(super) fn load_to(&mut self, ev: Ev, dst: u8, span: Span) -> R<()> {
        match ev {
            Ev::Const(cv) => self.emit_cv(dst, &cv, span),
            Ev::Temp(r) | Ev::Local { reg: r, .. } | Ev::LocalValue(r) => {
                self.emit_mov(dst, r, span);
                Ok(())
            }
            Ev::This => {
                if let Some(reg) = self.this_local(span)? {
                    self.emit_mov(dst, reg, span);
                    Ok(())
                } else {
                    self.emit_this(dst, span)
                }
            }
            Ev::Upval(index) => {
                self.emit_abx(Opcode::GetUpval, dst, index, span);
                Ok(())
            }
            Ev::Global(atom) => {
                let idx = self.chunk_atom_idx(atom)?;
                self.emit_abx(Opcode::GetGlobalIc, dst, idx, span);
                Ok(())
            }
            Ev::Prop {
                obj,
                slot,
                atom,
                span: pspan,
            } => {
                if let Some(slot) = slot {
                    self.emit_abc(Opcode::GetPropIc, dst, obj, slot, pspan);
                    return Ok(());
                }
                let mark = self.temp_mark();
                let key = self.alloc_temp()?;
                self.emit_atom_key_const(atom, key, pspan)?;
                self.emit_abc(Opcode::GetElem, dst, obj, key, pspan);
                self.free_temps(mark);
                Ok(())
            }
            Ev::Elem {
                obj,
                key,
                span: espan,
            } => {
                self.emit_abc(Opcode::GetElem, dst, obj, key, espan);
                Ok(())
            }
            Ev::PostUpdate {
                reg,
                imm,
                span: uspan,
            } => {
                self.emit_post_update(dst, reg, imm, uspan);
                Ok(())
            }
        }
    }

    pub(super) fn value_reg(&mut self, ev: Ev, span: Span) -> R<u8> {
        match ev {
            Ev::Temp(r) | Ev::Local { reg: r, .. } | Ev::LocalValue(r) => Ok(r),
            Ev::This => {
                if let Some(reg) = self.this_local(span)? {
                    return Ok(reg);
                }
                let tmp = self.alloc_temp()?;
                self.emit_this(tmp, span)?;
                Ok(tmp)
            }
            other => {
                let tmp = self.alloc_temp()?;
                self.load_to(other, tmp, span)?;
                Ok(tmp)
            }
        }
    }

    fn this_local(&mut self, span: Span) -> R<Option<u8>> {
        let atom = self.atom_this;
        match self.resolve_name(atom, span.start)? {
            Resolved::Local { reg, .. } => Ok(Some(reg)),
            _ => Ok(None),
        }
    }

    pub(super) fn finish(&mut self, ev: Ev, dst: Option<u8>, span: Span) -> R<()> {
        match dst {
            Some(d) => self.load_to(ev, d, span),
            None => match ev {
                Ev::Const(_) | Ev::Local { .. } | Ev::LocalValue(_) | Ev::Temp(_) | Ev::This => {
                    Ok(())
                }
                Ev::PostUpdate {
                    reg,
                    imm,
                    span: uspan,
                } => {
                    self.emit_abci(Opcode::UpdateNumeric, reg, reg, imm, uspan);
                    Ok(())
                }
                other => {
                    let mark = self.temp_mark();
                    let tmp = self.alloc_temp()?;
                    self.load_to(other, tmp, span)?;
                    self.free_temps(mark);
                    Ok(())
                }
            },
        }
    }

    fn emit_branch_false_ev(&mut self, ev: Ev, label: usize, span: Span) -> R<()> {
        let reg = self.value_reg(ev, span)?;
        self.emit_jmp_if_false_label(reg, label, span);
        Ok(())
    }
}
