// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Template literal and tagged-template lowering.

use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::*;

impl<'a> Compiler<'a> {
    pub(crate) fn emit_template(
        &mut self,
        dst: u8,
        parts: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let items = self.arena.template_parts(parts);
        if items.is_empty() {
            self.emit_string_units(dst, &[], span)?;
            return Ok(());
        }
        let mut first = true;
        for part in items {
            match part {
                TemplatePart::Quasi(quasi) => {
                    let id = quasi.cooked.unwrap_or(quasi.raw);
                    let units = self.strings.units(id);
                    if first {
                        self.emit_string_units(dst, units, span)?;
                        first = false;
                    } else {
                        let mark = self.temp_mark();
                        let rhs = self.alloc_temp(span)?;
                        self.emit_string_units(rhs, units, span)?;
                        self.emit_abc(Opcode::Add, dst, dst, rhs, span);
                        self.free_temps(mark);
                    }
                }
                TemplatePart::Expr(expr) => {
                    let mark = self.temp_mark();
                    let rhs = self.alloc_temp(span)?;
                    self.compile_expr_to(*expr, rhs)?;
                    if first {
                        self.emit_undefined(dst, span);
                        first = false;
                    }
                    self.emit_abc(Opcode::Add, dst, dst, rhs, span);
                    self.free_temps(mark);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn emit_tagged_template(
        &mut self,
        dst: u8,
        tag: ExprId,
        parts: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let quasi_ids: Vec<(StrId, StrId)> = self
            .arena
            .template_parts(parts)
            .iter()
            .filter_map(|p| match p {
                TemplatePart::Quasi(q) => Some((q.cooked.unwrap_or(q.raw), q.raw)),
                _ => None,
            })
            .collect();
        let exprs: Vec<ExprId> = self
            .arena
            .template_parts(parts)
            .iter()
            .filter_map(|p| match p {
                TemplatePart::Expr(e) => Some(*e),
                _ => None,
            })
            .collect();
        let argc = 1 + exprs.len();
        if !self.temps_fit(2 + argc as u16) {
            return self.emit_large_tagged_template(dst, tag, &quasi_ids, &exprs, span);
        }
        let mark = self.temp_mark();
        let base = self.alloc_temps(2 + argc as u16, span)?;
        let result = self.emit_tagged_inner(base, dst, tag, &quasi_ids, &exprs, span);
        self.free_temps(mark);
        result
    }

    fn emit_large_tagged_template(
        &mut self,
        dst: u8,
        tag: ExprId,
        quasi_ids: &[(StrId, StrId)],
        exprs: &[ExprId],
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let base = self.alloc_temps(2, span)?;
        self.emit_callee(tag, base, span)?;
        let tpl = self.alloc_temp(span)?;
        self.emit_template_object(tpl, quasi_ids, span)?;
        let holder_mark = self.temp_mark();
        let holder = self.alloc_temp(span)?;
        let start = self.ctx().locals_next + self.ctx().temp_live;
        self.emit_ext(ExtOp::NewArray, u16::from(holder), u32::from(start), span);
        let index = self.alloc_temp(span)?;
        self.emit_number(index, 0.0, span)?;
        self.emit_abc(Opcode::SetElem, holder, index, tpl, span);
        self.emit_abci(Opcode::AddIntImm, index, index, 1, span);
        for &expr in exprs {
            let elem_mark = self.temp_mark();
            let value = self.alloc_temp(span)?;
            self.compile_expr_to(expr, value)?;
            self.emit_abc(Opcode::SetElem, holder, index, value, span);
            self.emit_abci(Opcode::AddIntImm, index, index, 1, span);
            self.free_temps(elem_mark);
        }
        self.free_temps(holder_mark);
        let payload = u32::from(holder) | (1u32 << 8) | (1u32 << 16);
        self.emit_ext(ExtOp::CallSpread, base as u16, payload, span);
        if base != dst {
            self.emit_mov(dst, base, span);
        }
        self.free_temps(mark);
        Ok(())
    }

    fn emit_string_array(
        &mut self,
        dst: u8,
        items: &[(StrId, StrId)],
        raw: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let count = items.len();
        let used = usize::from(self.ctx().locals_next + self.ctx().temp_live);
        if used + count + 32 <= usize::from(crate::compiler::emit::MAX_LOCAL_REG) {
            let mark = self.temp_mark();
            let base = self.alloc_temps(count as u16, span)?;
            for (i, &(cooked, raw_id)) in items.iter().enumerate() {
                let units = self.strings.units(if raw { raw_id } else { cooked });
                self.emit_string_units(base + i as u8, units, span)?;
            }
            let payload = u32::from(base) | ((count as u32) << 8);
            self.emit_ext(ExtOp::NewArray, u16::from(dst), payload, span);
            self.free_temps(mark);
            return Ok(());
        }
        let mark = self.temp_mark();
        let start = self.ctx().locals_next + self.ctx().temp_live;
        self.emit_ext(ExtOp::NewArray, u16::from(dst), u32::from(start), span);
        let index = self.alloc_temp(span)?;
        self.emit_number(index, 0.0, span)?;
        for &(cooked, raw_id) in items.iter() {
            let elem_mark = self.temp_mark();
            let value = self.alloc_temp(span)?;
            let units = self.strings.units(if raw { raw_id } else { cooked });
            self.emit_string_units(value, units, span)?;
            self.emit_abc(Opcode::SetElem, dst, index, value, span);
            self.emit_abci(Opcode::AddIntImm, index, index, 1, span);
            self.free_temps(elem_mark);
        }
        self.free_temps(mark);
        Ok(())
    }

    fn emit_template_object(
        &mut self,
        template_reg: u8,
        quasi_ids: &[(StrId, StrId)],
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        self.emit_string_array(template_reg, quasi_ids, false, span)?;
        let raw_reg = self.alloc_temp(span)?;
        self.emit_string_array(raw_reg, quasi_ids, true, span)?;
        let key_reg = self.alloc_temp(span)?;
        let raw_atom = self.atoms.intern("raw");
        self.emit_atom_key_const(raw_atom, key_reg, span)?;
        let raw_prop_payload = template_reg as u32
            | ((key_reg as u32) << 8)
            | ((raw_reg as u32) << 16)
            | (COMPUTED_FROZEN_DATA << 24);
        self.emit_ext(ExtOp::DefineComputedProp, 0, raw_prop_payload, span);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_tagged_inner(
        &mut self,
        base: u8,
        dst: u8,
        tag: ExprId,
        quasi_ids: &[(StrId, StrId)],
        exprs: &[ExprId],
        span: Span,
    ) -> Result<(), JsError> {
        let argc = 1 + exprs.len();
        self.emit_callee(tag, base, span)?;
        let template_reg = base + 2;
        self.emit_template_object(template_reg, quasi_ids, span)?;
        for (i, expr) in exprs.iter().enumerate() {
            self.compile_expr_to(*expr, base + 3 + i as u8)?;
        }
        self.emit_abc(Opcode::Call, base, argc as u8, 0, span);
        self.emit_mov(dst, base, span);
        Ok(())
    }
}

/// High payload byte value selecting a non-writable non-enumerable data property.
pub(crate) const COMPUTED_FROZEN_DATA: u32 = 3;
