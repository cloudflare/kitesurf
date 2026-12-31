// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Call, array literal, and destination-reuse lowering helpers.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::{Compiler, MAX_LOCAL_REG};
use crate::compiler::expr::unwrap_paren;
use crate::compiler::ic_slots::OWNED_IC_SLOT_LIMIT;
use crate::compiler::private_names::PRIVATE_ACCESS;
use crate::compiler::scope::BindingKind;
use crate::compiler::spill::{out_of_registers, reg_count, reg_index, too_many_arguments};
use crate::error::{ErrorKind, Span, error};
use crate::parser::PError as JsError;
use crate::parser::ast::*;

/// Temp registers kept free above an array literal window for nested elements.
const ARRAY_WINDOW_HEADROOM: usize = 32;

impl<'a> Compiler<'a> {
    pub(crate) fn args_have_spread(&self, args: Range) -> bool {
        self.arena
            .expr_items(args)
            .iter()
            .any(|&id| matches!(self.arena.expr(id).kind, ExprKind::Spread { .. }))
    }

    /// Emits a property load through a fresh key temp when there is no inline cache slot.
    pub(crate) fn emit_atom_get_fallback(
        &mut self,
        dst: u8,
        obj: u8,
        atom: Atom,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let key = self.alloc_temp(span)?;
        self.emit_atom_key_const(atom, key, span)?;
        self.emit_abc(Opcode::GetElem, dst, obj, key, span);
        self.free_temps(mark);
        Ok(())
    }

    /// Loads a named property, taking an inline cache slot when `reusable` allows sharing one.
    #[optimize(size)]
    pub(crate) fn emit_atom_get(
        &mut self,
        dst: u8,
        obj: u8,
        atom: Atom,
        reusable: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let slot = match reusable {
            true => self.reusable_ic_slot(atom),
            false => self.ic_slot(atom),
        };
        match slot {
            Some(slot) => {
                self.emit_abc(Opcode::GetPropIc, dst, obj, slot, span);
                Ok(())
            }
            None => self.emit_atom_get_fallback(dst, obj, atom, span),
        }
    }

    /// Loads a computed property through a temporary key register.
    pub(crate) fn emit_computed_get(
        &mut self,
        dst: u8,
        obj: u8,
        key_expr: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let key = self.alloc_temp(span)?;
        self.compile_expr_to(key_expr, key)?;
        self.emit_abc(Opcode::GetElem, dst, obj, key, span);
        self.free_temps(mark);
        Ok(())
    }

    /// Compiles call arguments into the window starting at `first`; with `wrap`, each is
    /// materialized into an array in source order so spreads iterate before later arguments.
    #[optimize(size)]
    pub(crate) fn emit_call_args(
        &mut self,
        first: u8,
        arg_ids: &[ExprId],
        wrap: bool,
        span: Span,
    ) -> Result<(), JsError> {
        if arg_ids.len() > usize::from(u16::MAX) {
            return Err(too_many_arguments());
        }
        for (index, &arg) in arg_ids.iter().enumerate() {
            let offset = usize::from(first)
                .checked_add(index)
                .ok_or_else(out_of_registers)?;
            let reg = reg_index(offset)?;
            if let ExprKind::Spread { arg: inner } = self.arena.expr(arg).kind {
                self.compile_expr_to(inner, reg)?;
                if wrap {
                    let payload = u32::from(reg) | (1u32 << 8);
                    let spread_span = self.arena.expr(arg).span;
                    self.emit_ext(
                        ExtOp::NewArrayWithSpread,
                        u16::from(reg),
                        payload,
                        spread_span,
                    );
                }
            } else {
                self.compile_expr_to(arg, reg)?;
                if wrap {
                    self.wrap_spread_argument(reg, span);
                }
            }
        }
        Ok(())
    }

    /// Finishes a call whose function is in `base` with a spread argument array at `base + 2`.
    fn emit_spread_tail(
        &mut self,
        dst: u8,
        base: u8,
        arg_ids: &[ExprId],
        want_result: bool,
        span: Span,
    ) -> Result<(), JsError> {
        self.emit_argument_array(base + 2, arg_ids, span)?;
        let payload = u32::from(base + 2) | (1u32 << 8) | (1u32 << 16);
        self.emit_ext(ExtOp::CallSpread, base as u16, payload, span);
        if want_result {
            self.emit_mov(dst, base, span);
        }
        Ok(())
    }

    /// Finishes a non-spread call whose function is in `base` and receiver in `base + 1`.
    fn emit_call_tail(
        &mut self,
        dst: u8,
        base: u8,
        argc: u8,
        arg_ids: &[ExprId],
        slot: Option<u8>,
        span: Span,
    ) -> Result<(), JsError> {
        self.emit_call_args(base + 2, arg_ids, false, span)?;
        match slot {
            Some(slot) => self.emit_abc(Opcode::CallMethodIc, base, argc, slot, span),
            None => self.emit_abc(Opcode::Call, base, argc, 0, span),
        }
        self.emit_mov(dst, base, span);
        Ok(())
    }

    /// Reuses an existing inline cache slot for `atom` before allocating another.
    pub(crate) fn reusable_ic_slot(&mut self, atom: Atom) -> Option<u8> {
        let f = self.ctx_mut();
        if let Some(slot) = f.shared_ic_slot(atom) {
            return Some(slot);
        }
        if f.ic_atoms.len() >= OWNED_IC_SLOT_LIMIT {
            return None;
        }
        Some(f.push_shared_ic(atom))
    }

    /// Wraps a non-spread call argument so spread flattening keeps it as one value.
    pub(crate) fn wrap_spread_argument(&mut self, reg: u8, span: Span) {
        let payload = u32::from(reg) | (1u32 << 8);
        self.emit_ext(ExtOp::NewArray, u16::from(reg), payload, span);
    }

    #[optimize(size)]
    pub(super) fn emit_const_array_expr(
        &mut self,
        dst: u8,
        ast_idx: u32,
        span: Span,
    ) -> Result<(), JsError> {
        let const_array = self.arena.const_arrays[ast_idx as usize].clone();
        let index = u32::try_from(self.ctx().const_arrays.len())
            .map_err(|_| JsError::from(error(ErrorKind::RangeError, "Too many constant arrays")))?;
        self.ctx_mut().const_arrays.push(const_array);
        self.emit_ext(ExtOp::NewConstArray, u16::from(dst), index, span);
        Ok(())
    }

    /// Compiles an array literal, chunking large literals below the register cap.
    #[optimize(size)]
    pub(super) fn emit_array_expr(
        &mut self,
        dst: u8,
        elems: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        let items = arena.array_elems(elems);
        let has_spread = items.iter().any(|elem| {
            matches!(
                elem,
                ArrayElem::Expr(id)
                    if matches!(self.arena.expr(*id).kind, ExprKind::Spread { .. })
            )
        });
        if has_spread {
            return self.emit_spread_array_chunked(dst, items, span);
        }
        if items.len() >= CONST_ARRAY_MIN_LEN
            && items.len() <= crate::builtins::MAX_DENSE_ARRAY_LEN as usize
        {
            let packed = pack_const_array(arena, items, &mut |id| self.pool_str_const_value(id));
            if let Some(const_array) = packed {
                if let ConstArray::Values(values) = &const_array {
                    for &value in values.iter().filter(|value| value.is_string()) {
                        self.intern_const(value)?;
                    }
                }
                let index = self.ctx().const_arrays.len();
                if let Ok(index) = u32::try_from(index) {
                    self.ctx_mut().const_arrays.push(const_array);
                    self.emit_ext(ExtOp::NewConstArray, u16::from(dst), index, span);
                    return Ok(());
                }
            }
        }
        let used = usize::from(self.ctx().locals_next + self.ctx().temp_live);
        if self.window_allowed(items.len())
            && used + items.len() + ARRAY_WINDOW_HEADROOM <= usize::from(MAX_LOCAL_REG)
        {
            return self.emit_array_literal(dst, elems, span);
        }
        self.emit_array_chunked(dst, items, span)
    }

    fn emit_empty_array(&mut self, dst: u8, span: Span) -> Result<(), JsError> {
        let start = self.ctx().locals_next + self.ctx().temp_live;
        let start = u8::try_from(start).map_err(|_| {
            JsError::from(error(
                ErrorKind::SyntaxError,
                crate::compiler::spill::OUT_OF_REGISTERS,
            ))
        })?;
        self.emit_ext(ExtOp::NewArray, u16::from(dst), u32::from(start), span);
        Ok(())
    }

    #[optimize(size)]
    fn emit_array_chunked(
        &mut self,
        dst: u8,
        items: &[ArrayElem],
        span: Span,
    ) -> Result<(), JsError> {
        const SMI_INDEX_LIMIT: usize = 32_768;
        let mark = self.temp_mark();
        let target = self.array_target_reg(dst, span)?;
        self.emit_empty_array(target, span)?;
        for (index, elem) in items.iter().take(SMI_INDEX_LIMIT).enumerate() {
            let elem_mark = self.temp_mark();
            let value = self.array_elem_reg(elem, span)?;
            let key = self.alloc_temp(span)?;
            self.emit_number(key, index as f64, span)?;
            self.emit_abc(Opcode::SetElem, target, key, value, span);
            self.free_temps(elem_mark);
        }
        if items.len() > SMI_INDEX_LIMIT {
            let key = self.alloc_temp(span)?;
            self.emit_number(key, 32767.0, span)?;
            self.emit_abci(Opcode::AddIntImm, key, key, 1, span);
            for elem in &items[SMI_INDEX_LIMIT..] {
                let elem_mark = self.temp_mark();
                let value = self.array_elem_reg(elem, span)?;
                self.emit_abc(Opcode::SetElem, target, key, value, span);
                self.emit_abci(Opcode::AddIntImm, key, key, 1, span);
                self.free_temps(elem_mark);
            }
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

    #[optimize(size)]
    fn emit_spread_array_chunked(
        &mut self,
        dst: u8,
        items: &[ArrayElem],
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let target = self.array_target_reg(dst, span)?;
        let index = self.alloc_temp(span)?;
        // A copy such as `[...list]` is complete after one instruction. Any later element is
        // stored on its own.
        let items = if let Some(ArrayElem::Expr(id)) = items.first()
            && let ExprKind::Spread { arg } = self.arena.expr(*id).kind
        {
            self.emit_spread_array(target, arg, span)?;
            if items.len() > 1 {
                self.emit_array_length(index, target, span)?;
            }
            &items[1..]
        } else {
            self.emit_empty_array(target, span)?;
            self.emit_number(index, 0.0, span)?;
            items
        };
        for elem in items {
            let elem_mark = self.temp_mark();
            if let ArrayElem::Expr(id) = elem
                && let ExprKind::Spread { arg } = self.arena.expr(*id).kind
            {
                self.emit_spread_append(target, index, arg, span)?;
            } else {
                let value = self.array_elem_reg(elem, span)?;
                self.emit_abc(Opcode::SetElem, target, index, value, span);
                self.emit_abci(Opcode::AddIntImm, index, index, 1, span);
            }
            self.free_temps(elem_mark);
        }
        self.emit_mov(dst, target, span);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_spread_array(&mut self, dst: u8, arg: ExprId, span: Span) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let win = self.alloc_temps(1, span)?;
        self.compile_expr_to(arg, win)?;
        let payload = u32::from(win) | (1u32 << 8);
        self.emit_ext(ExtOp::NewArrayWithSpread, u16::from(dst), payload, span);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_array_length(&mut self, dst: u8, array: u8, span: Span) -> Result<(), JsError> {
        let length_atom = self.atoms.intern("length");
        self.emit_atom_get(dst, array, length_atom, true, span)
    }

    #[optimize(size)]
    fn emit_spread_append(
        &mut self,
        dst: u8,
        index: u8,
        arg: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let chunk = self.alloc_temp(span)?;
        self.emit_spread_array(chunk, arg, span)?;
        let length = self.alloc_temp(span)?;
        self.emit_array_length(length, chunk, span)?;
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

    pub(crate) fn is_scratch_reg(&self, reg: u8) -> bool {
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

    #[optimize(size)]
    pub(super) fn binary_left_operand(
        &mut self,
        left: ExprId,
        right: ExprId,
        dst: u8,
        span: Span,
    ) -> Result<u8, JsError> {
        if let Some(reg) = self.try_direct_local(left)? {
            if self.may_change_local(left, right)? {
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

    /// Evaluates `args` left-to-right into a fresh dense Array in `dst` (constant registers).
    #[optimize(size)]
    pub(crate) fn emit_argument_array(
        &mut self,
        dst: u8,
        arg_ids: &[ExprId],
        span: Span,
    ) -> Result<(), JsError> {
        if arg_ids.len() > usize::from(u16::MAX) {
            return Err(too_many_arguments());
        }
        let arena = self.arena;
        let mark = self.temp_mark();
        let target = self.array_target_reg(dst, span)?;
        self.emit_empty_array(target, span)?;
        let index = self.alloc_temp(span)?;
        self.emit_number(index, 0.0, span)?;
        for &arg in arg_ids {
            let elem_mark = self.temp_mark();
            if let ExprKind::Spread { arg: inner } = arena.expr(arg).kind {
                self.emit_spread_append(target, index, inner, span)?;
            } else {
                let reg = if let Some(reg) = self.try_direct_local(arg)? {
                    reg
                } else {
                    let reg = self.alloc_temp(span)?;
                    self.compile_expr_to(arg, reg)?;
                    reg
                };
                self.emit_abc(Opcode::SetElem, target, index, reg, span);
                self.emit_abci(Opcode::AddIntImm, index, index, 1, span);
            }
            self.free_temps(elem_mark);
        }
        self.emit_mov(dst, target, span);
        self.free_temps(mark);
        Ok(())
    }

    /// Large call via `CallSpread` with one array argument holder.
    #[optimize(size)]
    pub(crate) fn emit_large_call(
        &mut self,
        dst: u8,
        callee: super::LargeCall,
        arg_ids: &[ExprId],
        want_result: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let base = self.alloc_temps(3, span)?;
        match callee {
            super::LargeCall::Plain(callee) => self.emit_callee(callee, base, span)?,
            super::LargeCall::Method { object, atom } => {
                self.compile_expr_to(object, base + 1)?;
                self.emit_atom_get(base, base + 1, atom, true, span)?;
            }
            super::LargeCall::Computed { object, key } => {
                self.compile_expr_to(object, base + 1)?;
                self.emit_computed_get(base, base + 1, key, span)?;
            }
            super::LargeCall::Private { object, raw } => {
                self.compile_expr_to(object, base + 1)?;
                self.emit_private_get(base, base + 1, raw, span)?;
            }
            super::LargeCall::Super(property) => {
                self.emit_super_callee(base, property, span)?;
            }
        }
        self.emit_spread_tail(dst, base, arg_ids, want_result, span)?;
        self.free_temps(mark);
        Ok(())
    }

    /// Returns the register of the `arguments` object that `x.apply(y, arguments)` may have to
    /// make. `Scan` has to refuse every function with a use that this does not recognize.
    #[optimize(size)]
    pub(crate) fn applied_arguments(&self, callee: ExprId, args: &[ExprId]) -> Option<u8> {
        if self.ctx().kept_arguments == 0
            || self.ctx().arguments_length_reg.is_some()
            || !self.is_method_call(callee)
        {
            return None;
        }
        let &[this, list] = args else { return None };
        let ExprKind::Member {
            property: MemberProp::Ident(name),
            ..
        } = self.arena.expr(callee).kind
        else {
            return None;
        };
        let list = unwrap_paren(self.arena, list);
        let applied = self.atoms.resolve(name) == Some("apply")
            && !matches!(self.arena.expr(this).kind, ExprKind::Spread { .. })
            && matches!(self.arena.expr(list).kind,
                ExprKind::Identifier(atom) if atom == self.atom_arguments);
        let binding = self
            .local_binding(self.atom_arguments)
            .filter(|_| applied)?;
        (binding.kind == BindingKind::Arguments).then_some(binding.reg)
    }

    /// Reads `apply` before `this` is evaluated, like any call whose arguments can run code. The
    /// last register of the window is for the object, if the call turns out to need one.
    #[optimize(size)]
    pub(crate) fn emit_apply_arguments(
        &mut self,
        base: u8,
        list: u8,
        callee: ExprId,
        this: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let ExprKind::Member {
            object,
            property: MemberProp::Ident(name),
            ..
        } = self.arena.expr(callee).kind
        else {
            return Err(error(ErrorKind::InternalError, "not a method call").into());
        };
        let window = self.alloc_temps(3, span)?;
        debug_assert_eq!(window, base + 1);
        self.compile_expr_to(object, base + 1)?;
        if let Some(slot) = self.reusable_ic_slot(name) {
            self.emit_abc(Opcode::GetPropIc, base, base + 1, slot, span);
        } else {
            self.emit_atom_key_const(name, base + 2, span)?;
            self.emit_abc(Opcode::GetElem, base, base + 1, base + 2, span);
        }
        self.compile_expr_to(this, base + 2)?;
        self.emit_abc(Opcode::ApplyArguments, base, list, 0, span);
        Ok(())
    }

    /// Large `o.m(args...)` (Member Ident, non-optional, non-super).
    #[optimize(size)]
    pub(crate) fn emit_large_method_call(
        &mut self,
        dst: u8,
        callee: ExprId,
        arg_ids: &[ExprId],
        want_result: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let ExprKind::Member {
            object, property, ..
        } = self.arena.expr(callee).kind
        else {
            return Err(error(ErrorKind::InternalError, "not a method call").into());
        };
        let MemberProp::Ident(atom) = property else {
            return Err(error(ErrorKind::InternalError, "not a method call").into());
        };
        let call = super::LargeCall::Method { object, atom };
        self.emit_large_call(dst, call, arg_ids, want_result, span)
    }

    #[optimize(size)]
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
        let argc = arg_ids.len();
        if !self.temps_fit(2 + argc) {
            let call = super::LargeCall::Computed {
                object,
                key: key_expr,
            };
            return self.emit_large_call(dst, call, arg_ids, true, span);
        }
        let mark = self.temp_mark();
        let base = self.alloc_temps(reg_count(2 + argc)?, span)?;
        self.compile_expr_to(object, base + 1)?;
        self.emit_element_of(base, (base + 1, key_expr), false, span, span)?;
        self.emit_call_tail(dst, base, reg_index(argc)?, arg_ids, None, span)?;
        self.free_temps(mark);
        Ok(())
    }

    #[optimize(size)]
    pub(super) fn emit_private_method_call(
        &mut self,
        dst: u8,
        object: ExprId,
        raw: Atom,
        args: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        let arg_ids = arena.expr_items(args);
        let argc = arg_ids.len();
        if !self.temps_fit(2 + argc) {
            let call = super::LargeCall::Private { object, raw };
            return self.emit_large_call(dst, call, arg_ids, true, span);
        }
        let mark = self.temp_mark();
        let base = self.alloc_temps(reg_count(2 + argc)?, span)?;
        self.compile_expr_to(object, base + 1)?;
        let slot = self.private_slot(raw, PRIVATE_ACCESS)?;
        if slot.is_none() {
            self.emit_private_get(base, base + 1, raw, span)?;
        }
        let slot = self.load_method_before(base, slot, arg_ids, span)?;
        self.emit_call_tail(dst, base, reg_index(argc)?, arg_ids, slot, span)?;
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
        let argc = arg_ids.len();
        let mark = self.temp_mark();
        let base = self.alloc_temps(reg_count(argc.max(1))?, span)?;
        for (i, &arg) in arg_ids.iter().enumerate() {
            let offset = usize::from(base)
                .checked_add(i)
                .ok_or_else(out_of_registers)?;
            self.compile_expr_to(arg, reg_index(offset)?)?;
        }
        let payload = u32::from(base) | (u32::from(reg_count(argc)?) << 8);
        self.emit_ext(ExtOp::DynamicImport, u16::from(dst), payload, span);
        self.free_temps(mark);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::string::{String, ToString};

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

    #[test]
    fn optional_chain_method_calls_preserve_receiver() {
        let source = "const box = { v: 10, inner() { return { w: this.v, get(k) { return this.w + k } } } }; \
                      [box.inner()?.get(5), box?.inner()?.get?.(7), box.missing?.()].join(',')";
        assert_eq!(
            eval_fresh(source).expect("optional chain receiver"),
            "15,17,"
        );
    }

    #[test]
    fn named_function_expression_and_deep_assignment_chain() {
        assert_eq!(
            eval_fresh("(function using() { return typeof using; })()").expect("named fn expr"),
            "function"
        );
        let depth = 150;
        let mut chain = String::from("7");
        for i in 0..depth {
            chain = format!("o.p{i}=({chain})");
        }
        let src = format!(
            "(function () {{ var o = {{}}; {chain}; return [o.p0, o.p{}, Object.keys(o).length].join(','); }})()",
            depth - 1
        );
        assert_eq!(eval_fresh(&src).expect("deep assignment"), "7,7,150");
        #[cfg(debug_assertions)]
        let gen_depth = 12;
        #[cfg(not(debug_assertions))]
        let gen_depth = 200;
        assert_eq!(
            eval_fresh(&format!(
                "function* walk(n) {{ if (n > 0) yield* walk(n - 1); yield n; }} [...walk({gen_depth})].length"
            ))
            .expect("nested yield*"),
            (gen_depth + 1).to_string()
        );
    }

    #[test]
    fn computed_method_call_spread_preserves_receiver() {
        let source = "const o = { a: 7, f(x, y) { return this.a + ':' + x + ':' + y } }; \
                      const k = 'f'; o[k](...[2, 3])";
        assert_eq!(
            eval_fresh(source).expect("computed method spread call"),
            "7:2:3"
        );
        let source = "const o = { a: 7, f(x, y) { return this.a + ':' + x + ':' + y } }; \
                      const k = 'f'; o[k](...[2], 3)";
        assert_eq!(
            eval_fresh(source).expect("computed method spread trailing"),
            "7:2:3"
        );
    }

    #[test]
    fn new_spread_call_keeps_trailing_argument() {
        let source = "function C(a, b, c) { this.r = a + ':' + b + ':' + c } \
                      const args = [1, 2]; new C(...args, 3).r";
        assert_eq!(
            eval_fresh(source).expect("new spread trailing argument"),
            "1:2:3"
        );
    }

    #[test]
    fn spread_call_keeps_non_spread_arguments_intact() {
        let source = "function f(...a) { return a.join('|') } \
                      const xs = [1, 2]; f(xs, ...xs, 'ab', [3])";
        assert_eq!(
            eval_fresh(source).expect("spread call non-spread arguments"),
            "1,2|1|2|ab|3"
        );
        let source = "const xs = [1, 2]; [...xs, 'ab', [3]].join('|')";
        assert_eq!(
            eval_fresh(source).expect("spread array non-spread elements"),
            "1|2|ab|3"
        );
    }

    #[test]
    fn super_call_forwards_spread_and_trailing_arguments() {
        let source = "class A { constructor(...a) { this.a = a } } \
                      class B extends A { constructor(...a) { super(...a, 'tail') } } \
                      new B(1, 2).a.join('|')";
        assert_eq!(
            eval_fresh(source).expect("super spread trailing argument"),
            "1|2|tail"
        );
    }

    #[test]
    fn large_functions_fall_back_after_inline_cache_cap() {
        let mut source = String::from("function probe(o) { let sum = 0; let skip = o?.q;");
        for index in 0..300 {
            source.push_str(&format!("o.p{index} = {index}; sum += o.p{index};"));
        }
        source.push_str("const { p0 } = o; return sum + ':' + p0; } probe({});");
        assert_eq!(
            eval_fresh(&source).expect("large property function"),
            "44850:0"
        );

        let mut source = String::from("function probe(o) { let sum = 0; let skip = o?.q;");
        for index in 0..300 {
            source.push_str(&format!("sum += o.p{index};"));
        }
        source.push_str("const { fresh } = o; return sum + ':' + fresh; } probe({});");
        assert_eq!(
            eval_fresh(&source).expect("large read-only property function"),
            "NaN:undefined"
        );
    }

    #[test]
    fn wide_local_slots_support_thousands_of_bindings() {
        let mut source = String::from("(() => {");
        for index in 0..3000 {
            source.push_str(&format!("let v{index} = {index};"));
        }
        source.push_str("return v1 + v2999; })()");
        assert_eq!(eval_fresh(&source).expect("wide local reads"), "3000");

        let mut source = String::from("(() => {");
        for index in 0..3000 {
            source.push_str(&format!("let v{index} = {index};"));
        }
        source.push_str("return () => v2999; })()()");
        assert_eq!(eval_fresh(&source).expect("wide local closure"), "2999");
    }

    #[test]
    fn wide_locals_with_blocks_and_closures() {
        let mut source = String::from("(() => {");
        for index in 0..300 {
            source.push_str(&format!("let v{index} = {index};"));
        }
        source.push_str("let o = { p: 1 }; let r; with (o) { r = p + v299; } return r; })()");
        assert_eq!(eval_fresh(&source).expect("wide with fallback"), "300");

        let mut source =
            String::from("(() => { let o = { p: 5 }; let g; with (o) { g = function() {");
        for index in 0..300 {
            source.push_str(&format!("let v{index} = {index};"));
        }
        source.push_str("return p + v84 + v299; }; } return g(); })()");
        assert_eq!(eval_fresh(&source).expect("wide with closure"), "388");
    }

    #[test]
    fn wide_locals_class_fields_patch_constructor() {
        let mut source = String::from("(() => { class C { x = 5; constructor() {");
        for index in 0..300 {
            source.push_str(&format!("let v{index} = {index};"));
        }
        source.push_str("this.y = v299; } } let c = new C(); return [c.x, c.y].join(':'); })()");
        assert_eq!(
            eval_fresh(&source).expect("wide base constructor fields"),
            "5:299"
        );

        let mut source = String::from(
            "(() => { class A { constructor() { this.a = 1; } } \
             class B extends A { b = 2; constructor() {",
        );
        for index in 0..300 {
            source.push_str(&format!("let v{index} = {index};"));
        }
        source.push_str(
            "super(); this.c = v299; } } let b = new B(); \
             return [b.a, b.b, b.c].join(':'); })()",
        );
        assert_eq!(
            eval_fresh(&source).expect("wide derived constructor fields"),
            "1:2:299"
        );
    }

    #[test]
    fn wide_locals_eval_captures_the_caller_slot() {
        let mut source = String::from("var v299 = 42; (() => {");
        for index in 0..300 {
            source.push_str(&format!("let v{index} = {index};"));
        }
        source.push_str(
            "const read = eval('() => v299'); const before = eval('v299'); \
             eval('v299 += v1'); return [before, v299, read(), v0]; })().concat(v299).join()",
        );
        assert_eq!(
            eval_fresh(&source).expect("wide local eval descriptor"),
            "299,300,300,0,42"
        );
    }

    #[test]
    fn array_elements_may_allocate_hidden_locals() {
        for (source, expected) in [
            ("[1, class A { static x = 1 }, 2][2]", "2"),
            (
                "[class A { static x = 3 }, 1, 2].map(v => v.x || v).join()",
                "3,1,2",
            ),
            ("var a; [9, ([a] = [4], a), 5].join() + a", "9,4,54"),
            ("var a, b; [b] = [[a] = [4]]; [a, b].join()", "4,4"),
            ("var a; [...'xy', ([a] = [4], a)].join()", "x,y,4"),
            ("var a; [, ([a] = [4], a), , 1].join()", ",4,,1"),
        ] {
            assert_eq!(eval_fresh(source).expect(source), expected, "{source}");
        }
    }

    #[test]
    fn wide_locals_close_upvals_preserve_outer_captured_wide_local() {
        let mut source = String::from("(() => {");
        for index in 0..299 {
            source.push_str(&format!("let v{index} = {index};"));
        }
        source.push_str(
            "let v299 = 1; let g = () => v299; let h; \
             { let x = 2; h = () => x; } v299 = 7; \
             return g() + ':' + h(); })()",
        );
        assert_eq!(
            eval_fresh(&source).expect("wide captured outer local"),
            "7:2"
        );
    }
}
