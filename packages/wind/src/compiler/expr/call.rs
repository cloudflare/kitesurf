// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Call, array literal, and destination-reuse lowering helpers.

use crate::compiler::bytecode::*;
use crate::compiler::emit::{Compiler, MAX_LOCAL_REG};
use crate::error::{ErrorKind, Span};
use crate::parser::PError as JsError;
use crate::parser::ast::*;

use super::expr_has_effects;

impl<'a> Compiler<'a> {
    pub(super) fn chain_needs_optional(&self, expr: ExprId) -> bool {
        let mut id = expr;
        loop {
            match &self.arena.expr(id).kind {
                ExprKind::Member {
                    object, optional, ..
                } => {
                    if *optional {
                        return true;
                    }
                    id = *object;
                }
                ExprKind::Call {
                    callee, optional, ..
                } => {
                    if *optional {
                        return true;
                    }
                    id = *callee;
                }
                _ => return false,
            }
        }
    }

    /// Compiles an array literal, chunking large literals below the register cap.
    pub(super) fn emit_array_expr(
        &mut self,
        dst: u8,
        elems: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        let items = arena.array_elems(elems);
        let used = usize::from(self.ctx().locals_next + self.ctx().temp_live);
        if used + items.len() <= usize::from(MAX_LOCAL_REG) {
            return self.emit_array_literal(dst, elems, span);
        }
        let has_spread = items.iter().any(|elem| {
            matches!(
                elem,
                ArrayElem::Expr(id)
                    if matches!(self.arena.expr(*id).kind, ExprKind::Spread { .. })
            )
        });
        if has_spread {
            self.emit_spread_array_chunked(dst, items, span)
        } else {
            self.emit_array_chunked(dst, items, span)
        }
    }

    fn emit_empty_array(&mut self, dst: u8, span: Span) -> Result<(), JsError> {
        let start = self.ctx().locals_next + self.ctx().temp_live;
        let start = u8::try_from(start).map_err(|_| {
            JsError::new(
                ErrorKind::InternalError,
                "register pressure exceeds 255 registers",
            )
        })?;
        self.emit_ext(ExtOp::NewArray, u16::from(dst), u32::from(start), span);
        Ok(())
    }

    fn emit_array_chunked(
        &mut self,
        dst: u8,
        items: &[ArrayElem],
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let target = self.array_target_reg(dst, span)?;
        self.emit_empty_array(target, span)?;
        for (index, elem) in items.iter().enumerate() {
            let elem_mark = self.temp_mark();
            let value = self.array_elem_reg(elem, span)?;
            let key = self.alloc_temp(span)?;
            self.emit_number(key, index as f64, span)?;
            self.emit_abc(Opcode::SetElem, target, key, value, span);
            self.free_temps(elem_mark);
        }
        self.emit_mov(dst, target, span);
        self.free_temps(mark);
        Ok(())
    }

    fn array_target_reg(&mut self, dst: u8, span: Span) -> Result<u8, JsError> {
        if self.is_scratch_reg(dst) {
            return Ok(dst);
        }
        self.alloc_temp(span)
    }

    fn array_elem_reg(&mut self, elem: &ArrayElem, span: Span) -> Result<u8, JsError> {
        match elem {
            ArrayElem::Hole => {
                let reg = self.alloc_temp(span)?;
                self.emit_load_prim(PrimKind::Empty, reg, span);
                Ok(reg)
            }
            ArrayElem::Expr(id) => {
                if let Some(reg) = self.try_direct_local(*id)? {
                    return Ok(reg);
                }
                let reg = self.alloc_temp(span)?;
                self.compile_expr_to(*id, reg)?;
                Ok(reg)
            }
        }
    }

    fn emit_spread_array_chunked(
        &mut self,
        dst: u8,
        items: &[ArrayElem],
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let target = self.array_target_reg(dst, span)?;
        self.emit_empty_array(target, span)?;
        let index = self.alloc_temp(span)?;
        self.emit_number(index, 0.0, span)?;
        for elem in items {
            let elem_mark = self.temp_mark();
            match elem {
                ArrayElem::Hole => {
                    let value = self.alloc_temp(span)?;
                    self.emit_load_prim(PrimKind::Empty, value, span);
                    self.emit_abc(Opcode::SetElem, target, index, value, span);
                    self.emit_abci(Opcode::AddIntImm, index, index, 1, span);
                }
                ArrayElem::Expr(id) => {
                    if let ExprKind::Spread { arg } = self.arena.expr(*id).kind {
                        self.emit_spread_append(target, index, arg, span)?;
                    } else {
                        let value = if let Some(reg) = self.try_direct_local(*id)? {
                            reg
                        } else {
                            let reg = self.alloc_temp(span)?;
                            self.compile_expr_to(*id, reg)?;
                            reg
                        };
                        self.emit_abc(Opcode::SetElem, target, index, value, span);
                        self.emit_abci(Opcode::AddIntImm, index, index, 1, span);
                    }
                }
            }
            self.free_temps(elem_mark);
        }
        self.emit_mov(dst, target, span);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_spread_append(
        &mut self,
        dst: u8,
        index: u8,
        arg: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let win = self.alloc_temps(1, span)?;
        self.compile_expr_to(arg, win)?;
        let chunk = self.alloc_temp(span)?;
        let payload = u32::from(win) | (1u32 << 8);
        self.emit_ext(ExtOp::NewArrayWithSpread, u16::from(chunk), payload, span);
        let length = self.alloc_temp(span)?;
        let length_atom = self.atoms.intern("length");
        if let Some(slot) = self.ic_slot(length_atom) {
            self.emit_abc(Opcode::GetPropIc, length, chunk, slot, span);
        } else {
            let key = self.alloc_temp(span)?;
            self.emit_atom_key_const(length_atom, key, span)?;
            self.emit_abc(Opcode::GetElem, length, chunk, key, span);
        }
        let cursor = self.alloc_temp(span)?;
        self.emit_number(cursor, 0.0, span)?;
        let cond = self.alloc_temp(span)?;
        let value = self.alloc_temp(span)?;
        let loop_label = self.new_label();
        let done_label = self.new_label();
        self.bind_label(loop_label);
        self.emit_abc(Opcode::Lt, cond, cursor, length, span);
        self.emit_jmp_if_false_label(cond, done_label, span);
        self.emit_abc(Opcode::GetElem, value, chunk, cursor, span);
        self.emit_abc(Opcode::SetElem, dst, index, value, span);
        self.emit_abci(Opcode::AddIntImm, cursor, cursor, 1, span);
        self.emit_abci(Opcode::AddIntImm, index, index, 1, span);
        self.emit_jmp_label(loop_label, span);
        self.bind_label(done_label);
        Ok(())
    }

    pub(super) fn is_scratch_reg(&self, reg: u8) -> bool {
        u16::from(reg) >= self.ctx().locals_next
    }

    pub(super) fn operand_reg_or_scratch(&mut self, expr: ExprId, dst: u8) -> Result<u8, JsError> {
        if let Some(reg) = self.try_direct_local(expr)? {
            return Ok(reg);
        }
        if self.is_scratch_reg(dst) {
            self.compile_expr_to(expr, dst)?;
            return Ok(dst);
        }
        let span = self.arena.expr(expr).span;
        let tmp = self.alloc_temp(span)?;
        self.compile_expr_to(expr, tmp)?;
        Ok(tmp)
    }

    pub(super) fn binary_left_operand(
        &mut self,
        left: ExprId,
        right: ExprId,
        dst: u8,
        span: Span,
    ) -> Result<u8, JsError> {
        if let Some(reg) = self.try_direct_local(left)? {
            if self.left_is_captured(left) && expr_has_effects(self.arena, right) {
                if self.is_scratch_reg(dst) {
                    self.emit_mov(dst, reg, span);
                    return Ok(dst);
                }
                let tmp = self.alloc_temp(span)?;
                self.emit_mov(tmp, reg, span);
                return Ok(tmp);
            }
            return Ok(reg);
        }
        self.operand_reg_or_scratch(left, dst)
    }

    pub(super) fn emit_computed_method_call(
        &mut self,
        dst: u8,
        object: ExprId,
        key_expr: ExprId,
        args: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        let arg_ids = arena.expr_items(args);
        let argc = arg_ids.len() as u16;
        let mark = self.temp_mark();
        let base = self.alloc_temps(2 + argc, span)?;
        self.compile_expr_to(object, base + 1)?;
        let key = self.alloc_temp(span)?;
        self.compile_expr_to(key_expr, key)?;
        self.emit_abc(Opcode::GetElem, base, base + 1, key, span);
        for (index, &arg) in arg_ids.iter().enumerate() {
            self.compile_expr_to(arg, base + 2 + index as u8)?;
        }
        self.emit_abc(Opcode::Call, base, argc as u8, 0, span);
        if base != dst {
            self.emit_mov(dst, base, span);
        }
        self.free_temps(mark);
        Ok(())
    }

    pub(super) fn emit_import_call(
        &mut self,
        dst: u8,
        args: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        let arg_ids = arena.expr_items(args);
        let argc = arg_ids.len() as u16;
        let mark = self.temp_mark();
        let base = self.alloc_temps(argc.max(1), span)?;
        for (i, &arg) in arg_ids.iter().enumerate() {
            self.compile_expr_to(arg, base + i as u8)?;
        }
        let payload = base as u32 | ((argc as u32) << 8);
        self.emit_ext(ExtOp::DynamicImport, dst as u16, payload, span);
        self.free_temps(mark);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::eval_fresh;

    #[test]
    fn large_array_literal_stays_below_register_cap() {
        let mut source = String::from("const a = [");
        for index in 0..600 {
            if index > 0 {
                source.push(',');
            }
            if index != 1 {
                source.push_str(&index.to_string());
            }
        }
        source.push_str("]; a.length + ':' + (1 in a) + ':' + a[599]");
        assert_eq!(
            eval_fresh(&source).expect("large array literal"),
            "600:false:599"
        );
    }

    #[test]
    fn large_spread_array_literal_stays_below_register_cap() {
        let mut source = String::from("const base = [1, 2, 3]; const a = [...base, 4");
        for index in 0..300 {
            source.push(',');
            source.push_str(&index.to_string());
        }
        source.push_str("]; a.length + ':' + a[0] + ':' + a[4] + ':' + a[303]");
        assert_eq!(
            eval_fresh(&source).expect("large spread array literal"),
            "304:1:0:299"
        );
    }

    #[test]
    fn large_array_assignment_reads_old_target_value() {
        let mut source = String::from("var a = 7; a = [a");
        for index in 0..300 {
            source.push(',');
            source.push_str(&index.to_string());
        }
        source.push_str("]; a[0] + ':' + a.length");
        assert_eq!(eval_fresh(&source).expect("array alias"), "7:301");

        let mut source = String::from("var a = [1, 2]; a = [...a");
        for index in 0..300 {
            source.push(',');
            source.push_str(&index.to_string());
        }
        source.push_str("]; a.length + ':' + a[0] + ':' + a[301]");
        assert_eq!(eval_fresh(&source).expect("spread alias"), "302:1:299");
    }

    #[test]
    fn long_binary_chain_stays_below_register_cap() {
        let source = format!("var x = 1; x{}", " + x".repeat(400));
        assert_eq!(eval_fresh(&source).expect("binary chain"), "401");
        let source = format!("var x = 0; x{}", " + 1".repeat(400));
        assert_eq!(eval_fresh(&source).expect("constant binary chain"), "400");
    }

    #[test]
    fn optional_chain_short_circuits_on_nullish_base() {
        assert_eq!(
            eval_fresh("null?.x.y").expect("optional chain"),
            "undefined"
        );
    }
}
