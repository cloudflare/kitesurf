// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Assignment, compound assignment, and update emission.

use crate::compiler::bytecode::*;
use crate::error::Span;
use crate::value::Value;

use super::expr::Ev;
use super::lexer::{Kw, P, Tk};
use super::ops::{Op, compound_op, folded_i8};
use super::{R, SinglePass};

impl SinglePass<'_> {
    fn rhs_pure_leaf(&mut self) -> R<bool> {
        let pure = match self.cur.kind {
            Tk::Number(_)
            | Tk::Str
            | Tk::Keyword(Kw::True)
            | Tk::Keyword(Kw::False)
            | Tk::Keyword(Kw::Null)
            | Tk::Keyword(Kw::This) => true,
            Tk::Ident(_) => {
                let next = self.peek()?;
                matches!(
                    next.kind,
                    Tk::Eof | Tk::Punct(P::Semicolon | P::Comma | P::RParen | P::RBrace)
                ) || next.line_before
            }
            _ => false,
        };
        Ok(pure)
    }

    fn load_prop(
        &mut self,
        dst: u8,
        obj: u8,
        slot: Option<u8>,
        atom: crate::atom::Atom,
        span: Span,
    ) -> R<()> {
        if let Some(slot) = slot {
            self.emit_abc(Opcode::GetPropIc, dst, obj, slot, span);
            return Ok(());
        }
        let mark = self.temp_mark();
        let key = self.alloc_temp()?;
        self.emit_atom_key_const(atom, key, span)?;
        self.emit_abc(Opcode::GetElem, dst, obj, key, span);
        self.free_temps(mark);
        Ok(())
    }

    fn store_prop(
        &mut self,
        obj: u8,
        value: u8,
        slot: Option<u8>,
        atom: crate::atom::Atom,
        span: Span,
    ) -> R<()> {
        if let Some(slot) = slot {
            self.emit_abc(Opcode::SetPropIc, obj, value, slot, span);
            return Ok(());
        }
        let mark = self.temp_mark();
        let key = self.alloc_temp()?;
        self.emit_atom_key_const(atom, key, span)?;
        self.emit_abc(Opcode::SetElem, obj, key, value, span);
        self.free_temps(mark);
        Ok(())
    }

    pub(super) fn emit_assign(&mut self, target: Ev, p: P, span: Span) -> R<Ev> {
        let pure = self.rhs_pure_leaf()?;
        let prev_dst = self.pending_dst;
        self.pending_dst = None;
        let result = if p == P::Assign {
            self.emit_plain_assign(target, pure, span)
        } else if let Some(op) = compound_op(p) {
            self.emit_compound_assign(target, op, span)
        } else {
            Err(())
        };
        self.pending_dst = prev_dst;
        result
    }

    fn materialize_store_value(&mut self, value: Ev, span: Span) -> R<(u8, Ev)> {
        match value {
            Ev::Temp(r) => Ok((r, Ev::Temp(r))),
            Ev::Local { reg, .. } | Ev::LocalValue(reg) => Ok((reg, Ev::LocalValue(reg))),
            Ev::Const(cv) => {
                let r = self.alloc_temp()?;
                self.emit_cv(r, &cv, span)?;
                Ok((r, Ev::Temp(r)))
            }
            other => {
                let r = self.alloc_temp()?;
                self.load_to(other, r, span)?;
                Ok((r, Ev::Temp(r)))
            }
        }
    }

    fn emit_plain_assign(&mut self, target: Ev, pure: bool, span: Span) -> R<Ev> {
        match target {
            Ev::Local { reg, .. } => {
                self.parse_assignment_into(reg)?;
                Ok(Ev::LocalValue(reg))
            }
            Ev::Upval(index) => {
                let value = self.parse_assignment()?;
                let (res, out) = self.materialize_store_value(value, span)?;
                self.emit_abx(Opcode::SetUpval, res, index, span);
                Ok(out)
            }
            Ev::Global(atom) => {
                let idx = self.chunk_atom_idx(atom)?;
                let value = self.parse_assignment()?;
                let (res, out) = self.materialize_store_value(value, span)?;
                self.emit_ext(ExtOp::SetGlobalIc, u16::from(res), u32::from(idx), span);
                Ok(out)
            }
            Ev::Prop {
                obj,
                slot,
                atom,
                span: pspan,
            } => {
                let stable = if pure || obj == 0 {
                    obj
                } else {
                    let tmp = self.alloc_temp()?;
                    self.emit_mov(tmp, obj, pspan);
                    tmp
                };
                let value = self.parse_assignment()?;
                let (res, out) = self.materialize_store_value(value, span)?;
                self.store_prop(stable, res, slot, atom, pspan)?;
                Ok(out)
            }
            Ev::Elem {
                obj,
                key,
                span: espan,
            } => {
                let stable_obj = if pure || obj == 0 {
                    obj
                } else {
                    let o = self.alloc_temp()?;
                    self.emit_mov(o, obj, espan);
                    o
                };
                let stable_key = if pure {
                    key
                } else {
                    let k = self.alloc_temp()?;
                    self.emit_mov(k, key, espan);
                    k
                };
                let value = self.parse_assignment()?;
                let (res, out) = self.materialize_store_value(value, span)?;
                self.emit_abc(Opcode::SetElem, stable_obj, stable_key, res, span);
                Ok(out)
            }
            _ => Err(()),
        }
    }

    fn emit_compound_assign(&mut self, target: Ev, op: Op, span: Span) -> R<Ev> {
        match target {
            Ev::Local { reg, .. } => {
                let rhs = self.parse_assignment()?;
                if matches!(op, Op::Add | Op::Sub)
                    && let Ev::Const(cv) = &rhs
                    && let Some(v) = folded_i8(cv)
                {
                    let imm = if op == Op::Add {
                        Some(v)
                    } else {
                        let neg = -(v as i16);
                        if (-(i8::MAX as i16 + 1)..=i8::MAX as i16).contains(&neg) {
                            Some(neg as i8)
                        } else {
                            None
                        }
                    };
                    if let Some(imm) = imm {
                        self.emit_abci(Opcode::AddIntImm, reg, reg, imm, span);
                        return Ok(Ev::LocalValue(reg));
                    }
                }
                let right = self.value_reg(rhs, span)?;
                self.emit_binary_regs(reg, op, reg, right, span)?;
                Ok(Ev::LocalValue(reg))
            }
            Ev::Upval(index) => {
                let old = self.alloc_temp()?;
                self.emit_abx(Opcode::GetUpval, old, index, span);
                let rhs = self.parse_assignment()?;
                let right = self.value_reg(rhs, span)?;
                let new = self.alloc_temp()?;
                self.emit_binary_regs(new, op, old, right, span)?;
                self.emit_abx(Opcode::SetUpval, new, index, span);
                Ok(Ev::Temp(new))
            }
            Ev::Global(atom) => {
                let idx = self.chunk_atom_idx(atom)?;
                let old = self.alloc_temp()?;
                self.emit_abx(Opcode::GetGlobalIc, old, idx, span);
                let rhs = self.parse_assignment()?;
                let right = self.value_reg(rhs, span)?;
                let new = self.alloc_temp()?;
                self.emit_binary_regs(new, op, old, right, span)?;
                self.emit_ext(ExtOp::SetGlobalIc, u16::from(new), u32::from(idx), span);
                Ok(Ev::Temp(new))
            }
            Ev::Prop {
                obj,
                slot,
                atom,
                span: pspan,
            } => {
                let stable = self.alloc_temp()?;
                self.emit_mov(stable, obj, pspan);
                let old = self.alloc_temp()?;
                self.load_prop(old, stable, slot, atom, pspan)?;
                let rhs = self.parse_assignment()?;
                let right = self.value_reg(rhs, span)?;
                let new = self.alloc_temp()?;
                self.emit_binary_regs(new, op, old, right, span)?;
                self.store_prop(stable, new, slot, atom, pspan)?;
                Ok(Ev::Temp(new))
            }
            Ev::Elem {
                obj,
                key,
                span: espan,
            } => {
                let stable_obj = self.alloc_temp()?;
                self.emit_mov(stable_obj, obj, espan);
                let stable_key = self.alloc_temp()?;
                self.emit_mov(stable_key, key, espan);
                let old = self.alloc_temp()?;
                self.emit_abc(Opcode::GetElem, old, stable_obj, stable_key, espan);
                let rhs = self.parse_assignment()?;
                let right = self.value_reg(rhs, span)?;
                let new = self.alloc_temp()?;
                self.emit_binary_regs(new, op, old, right, span)?;
                self.emit_abc(Opcode::SetElem, stable_obj, stable_key, new, span);
                Ok(Ev::Temp(new))
            }
            _ => Err(()),
        }
    }

    pub(super) fn emit_update(&mut self, target: Ev, inc: bool, prefix: bool, span: Span) -> R<Ev> {
        let imm: i8 = if inc { 1 } else { -1 };
        if let Ev::Local { reg, .. } = target {
            if prefix {
                self.emit_abci(Opcode::AddIntImm, reg, reg, imm, span);
                return Ok(Ev::LocalValue(reg));
            }
            return Ok(Ev::PostUpdate { reg, imm, span });
        }
        let dst = self.alloc_temp()?;
        self.emit_update_into(target, inc, prefix, Some(dst), span)?;
        Ok(Ev::Temp(dst))
    }

    pub(super) fn emit_update_into(
        &mut self,
        target: Ev,
        inc: bool,
        prefix: bool,
        dst: Option<u8>,
        span: Span,
    ) -> R<()> {
        let imm: i8 = if inc { 1 } else { -1 };
        match target {
            Ev::Local { reg, .. } => {
                if dst.is_none() || prefix {
                    self.emit_abci(Opcode::AddIntImm, reg, reg, imm, span);
                    if let Some(d) = dst {
                        self.emit_mov(d, reg, span);
                    }
                    return Ok(());
                }
                let d = dst.unwrap_or(reg);
                if d == reg {
                    self.emit_abci(Opcode::AddIntImm, reg, reg, imm, span);
                } else {
                    self.emit_mov(d, reg, span);
                    self.emit_abci(Opcode::AddIntImm, reg, reg, imm, span);
                }
                Ok(())
            }
            Ev::Upval(index) => {
                let old = self.alloc_temp()?;
                self.emit_abx(Opcode::GetUpval, old, index, span);
                let new = self.alloc_temp()?;
                self.emit_update_step(new, old, inc, prefix, span)?;
                self.emit_abx(Opcode::SetUpval, new, index, span);
                let result = if prefix { new } else { old };
                if let Some(d) = dst {
                    self.emit_mov(d, result, span);
                }
                Ok(())
            }
            Ev::Global(atom) => {
                let idx = self.chunk_atom_idx(atom)?;
                let old = self.alloc_temp()?;
                self.emit_abx(Opcode::GetGlobalIc, old, idx, span);
                let new = self.alloc_temp()?;
                self.emit_update_step(new, old, inc, prefix, span)?;
                self.emit_ext(ExtOp::SetGlobalIc, u16::from(new), u32::from(idx), span);
                let result = if prefix { new } else { old };
                if let Some(d) = dst {
                    self.emit_mov(d, result, span);
                }
                Ok(())
            }
            Ev::Prop {
                obj,
                slot,
                atom,
                span: pspan,
            } => {
                let stable = self.alloc_temp()?;
                self.emit_mov(stable, obj, pspan);
                let old = self.alloc_temp()?;
                self.load_prop(old, stable, slot, atom, pspan)?;
                let new = self.alloc_temp()?;
                self.emit_update_step(new, old, inc, prefix, pspan)?;
                self.store_prop(stable, new, slot, atom, pspan)?;
                let result = if prefix { new } else { old };
                if let Some(d) = dst {
                    self.emit_mov(d, result, span);
                }
                Ok(())
            }
            Ev::Elem {
                obj,
                key,
                span: espan,
            } => {
                let stable_obj = self.alloc_temp()?;
                self.emit_mov(stable_obj, obj, espan);
                let stable_key = self.alloc_temp()?;
                self.emit_mov(stable_key, key, espan);
                let old = self.alloc_temp()?;
                self.emit_abc(Opcode::GetElem, old, stable_obj, stable_key, espan);
                let new = self.alloc_temp()?;
                self.emit_update_step(new, old, inc, prefix, espan)?;
                self.emit_abc(Opcode::SetElem, stable_obj, stable_key, new, espan);
                let result = if prefix { new } else { old };
                if let Some(d) = dst {
                    self.emit_mov(d, result, span);
                }
                Ok(())
            }
            _ => Err(()),
        }
    }

    /// Mirrors the AST update step: `+` would concatenate strings and reject BigInts, and the
    /// postfix result is `old` converted once in place.
    fn emit_update_step(&mut self, new: u8, old: u8, inc: bool, prefix: bool, span: Span) -> R<()> {
        let spec = BinaryConstOp::NumericSub;
        if !prefix {
            self.emit_binary_const_fused(spec, old, Value::from_i32(0), false, span, Some(old))?;
        }
        let step = Value::from_i32(if inc { -1 } else { 1 });
        self.emit_binary_const_fused(spec, old, step, false, span, Some(new))?;
        Ok(())
    }
}
