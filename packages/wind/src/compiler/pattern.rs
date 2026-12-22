// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Destructuring binding and assignment codegen.

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::{Compiler, PendingHandler};
use crate::compiler::expr::super_ops::ExcludedKey;
use crate::compiler::expr::{compound_binary, unwrap_paren};
use crate::compiler::scope::{BindingKind, Resolved};
use crate::parser::PError as JsError;
use crate::error::Span;
use crate::parser::ast::*;

#[derive(Clone, Copy)]
pub(super) struct IterState {
    iter: u8,
    next: u8,
    done: u8,
}

impl<'a> Compiler<'a> {
    fn call0_into(&mut self, callee: u8, receiver: u8, dst: u8, span: Span) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let base = self.alloc_temps(2, span)?;
        self.emit_mov(base, callee, span);
        self.emit_mov(base + 1, receiver, span);
        self.emit_abc(Opcode::Call, base, 0, 0, span);
        self.emit_mov(dst, base, span);
        self.free_temps(mark);
        Ok(())
    }
    fn emit_default_if_undefined(
        &mut self,
        init: ExprId,
        value_reg: u8,
        inferred_name: Option<Atom>,
        span: Span,
    ) -> Result<(), JsError> {
        let name = inferred_name.filter(|_| self.is_anonymous_function_definition(init));
        let skip = self.new_label();
        let mark = self.temp_mark();
        let cmp = self.alloc_temp(span)?;
        self.emit_load_prim(PrimKind::Undefined, cmp, span);
        self.emit_abc(Opcode::StrictEq, cmp, value_reg, cmp, span);
        self.emit_jmp_if_false_label(cmp, skip, span);
        self.compile_expr_to(init, value_reg)?;
        if let Some(atom) = name {
            self.emit_define_function_name(value_reg, atom, span)?;
        }
        self.bind_label(skip);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_require_object_coercible(&mut self, value_reg: u8, span: Span) -> Result<(), JsError> {
        let ok = self.new_label();
        self.emit_ext_nullish_jump(ExtOp::JmpIfNotNullish, value_reg, ok, span);
        self.emit_ext(ExtOp::ToObject, value_reg as u16, value_reg as u32, span);
        self.bind_label(ok);
        Ok(())
    }
    /// Binds a declaration/parameter pattern from a register value.
    pub(crate) fn bind_pattern_from_reg(
        &mut self,
        pat: PatId,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        if pat.is_none() {
            return Ok(());
        }
        let node = self.arena.pat(pat);
        match &node.kind {
            PatKind::Ident(atom) => self.store_name(*atom, value_reg, span),
            PatKind::Default { pat: inner, init } => {
                let (inner, init) = (*inner, *init);
                let name = match self.arena.pat(inner).kind {
                    PatKind::Ident(atom) if !inner.is_none() => Some(atom),
                    _ => None,
                };
                self.emit_default_if_undefined(init, value_reg, name, span)?;
                self.bind_pattern_from_reg(inner, value_reg, span)
            }
            PatKind::Rest(inner) => self.bind_pattern_from_reg(*inner, value_reg, span),
            PatKind::Array { elems } => self.bind_array_pattern(*elems, value_reg, span),
            PatKind::Object { props } => self.bind_object_pattern(*props, value_reg, span),
        }
    }
    fn bind_array_pattern(
        &mut self,
        elems: Range,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        let items = arena.pat_items(elems);
        let iter = self.emit_get_iterator(value_reg, span)?;
        let handler = self.emit_iter_open(span)?;
        let mut rest: Option<PatId> = None;
        for &item in items {
            if !item.is_none() && matches!(self.arena.pat(item).kind, PatKind::Rest(_)) {
                rest = Some(item);
                break;
            }
            let mark = self.temp_mark();
            let val = self.alloc_temp(span)?;
            self.emit_iter_step(&iter, val, span)?;
            if !item.is_none() {
                self.bind_pattern_from_reg(item, val, span)?;
            }
            self.free_temps(mark);
        }
        if let Some(rest_pat) = rest {
            let inner = match self.arena.pat(rest_pat).kind {
                PatKind::Rest(inner) => inner,
                _ => PatId::NONE,
            };
            let mark = self.temp_mark();
            let array = self.alloc_temp(span)?;
            self.emit_ext(ExtOp::NewArray, array as u16, 0, span);
            self.collect_iter_rest(array, &iter, span)?;
            self.bind_pattern_from_reg(inner, array, span)?;
            self.free_temps(mark);
        }
        self.emit_iter_guard(&iter, handler, span)
    }

    fn emit_iter_open(&mut self, span: Span) -> Result<(u8, usize, usize, usize), JsError> {
        let catch_reg = self.alloc_hidden_local(span)?;
        let try_start = self.new_label();
        let try_end = self.new_label();
        let handler = self.new_label();
        self.bind_label(try_start);
        Ok((catch_reg, try_start, try_end, handler))
    }

    fn emit_iter_guard(
        &mut self,
        iter: &IterState,
        handler: (u8, usize, usize, usize),
        span: Span,
    ) -> Result<(), JsError> {
        self.ctx_mut().yield_cleanups.pop();
        let (catch_reg, try_start, try_end, handler_label) = handler;
        self.bind_label(try_end);
        self.ctx_mut().handlers_pending.push(PendingHandler {
            try_start,
            try_end,
            handler: handler_label,
            catch_reg,
            is_finally: false,
        });
        self.emit_iter_close(iter, span)?;
        let after = self.new_label();
        self.emit_jmp_label(after, span);
        self.bind_label(handler_label);
        self.emit_iter_close_on_throw(iter, catch_reg, span)?;
        self.bind_label(after);
        Ok(())
    }

    fn emit_get_iterator(&mut self, source: u8, span: Span) -> Result<IterState, JsError> {
        let iter = self.alloc_hidden_local(span)?;
        let next = self.alloc_hidden_local(span)?;
        let done = self.alloc_hidden_local(span)?;
        self.emit_bool(false, done, span);
        let mark = self.temp_mark();
        let symbol_atom = self.atoms.intern("Symbol");
        let symbol_idx = self.chunk_atom_idx(symbol_atom)?;
        let global = self.alloc_temp(span)?;
        self.emit_abx(Opcode::GetGlobalIc, global, symbol_idx, span);
        let sym = self.alloc_temp(span)?;
        let iter_atom = self.atoms.intern("iterator");
        self.emit_get_prop_atom(sym, global, iter_atom, span)?;
        let method = self.alloc_temp(span)?;
        self.emit_abc(Opcode::GetElem, method, source, sym, span);
        self.call0_into(method, source, iter, span)?;
        let next_atom = self.atoms.intern("next");
        self.emit_get_prop_atom(next, iter, next_atom, span)?;
        self.free_temps(mark);
        let state = IterState { iter, next, done };
        self.push_yield_cleanup(super::stmt::YieldCleanup::Iterator(state));
        Ok(state)
    }

    fn emit_iter_step(&mut self, iter: &IterState, val_reg: u8, span: Span) -> Result<(), JsError> {
        self.emit_undefined(val_reg, span);
        let skip = self.new_label();
        self.emit_jmp_if_true_label(iter.done, skip, span);
        let mark = self.temp_mark();
        let catch_reg = self.alloc_hidden_local(span)?;
        let try_start = self.new_label();
        let try_end = self.new_label();
        let handler = self.new_label();
        let after = self.new_label();
        self.bind_label(try_start);
        let step = self.alloc_temp(span)?;
        self.call0_into(iter.next, iter.iter, step, span)?;
        let done_atom = self.atoms.intern("done");
        let done_val = self.alloc_temp(span)?;
        self.emit_get_prop_atom(done_val, step, done_atom, span)?;
        let not_done = self.new_label();
        let finished = self.new_label();
        self.emit_jmp_if_false_label(done_val, not_done, span);
        self.emit_bool(true, iter.done, span);
        self.emit_jmp_label(finished, span);
        self.bind_label(not_done);
        let value_atom = self.atoms.intern("value");
        self.emit_get_prop_atom(val_reg, step, value_atom, span)?;
        self.bind_label(finished);
        self.bind_label(try_end);
        self.ctx_mut().handlers_pending.push(PendingHandler {
            try_start,
            try_end,
            handler,
            catch_reg,
            is_finally: false,
        });
        self.emit_jmp_label(after, span);
        self.bind_label(handler);
        self.emit_bool(true, iter.done, span);
        self.emit_ext(ExtOp::Throw, catch_reg as u16, 0, span);
        self.bind_label(after);
        self.free_temps(mark);
        self.bind_label(skip);
        Ok(())
    }

    pub(super) fn emit_iter_close(&mut self, iter: &IterState, span: Span) -> Result<(), JsError> {
        let skip = self.new_label();
        self.emit_jmp_if_true_label(iter.done, skip, span);
        // A return injected at a yield still lies inside the pattern's exception guard.
        // A throwing close must not make that guard call return a second time.
        self.emit_bool(true, iter.done, span);
        let mark = self.temp_mark();
        let return_atom = self.atoms.intern("return");
        let ret = self.alloc_temp(span)?;
        self.emit_get_prop_atom(ret, iter.iter, return_atom, span)?;
        let skip_call = self.new_label();
        self.emit_ext_nullish_jump(ExtOp::JmpIfNullish, ret, skip_call, span);
        let result = self.alloc_temp(span)?;
        self.call0_into(ret, iter.iter, result, span)?;
        self.emit_check_object(result, span)?;
        self.bind_label(skip_call);
        self.free_temps(mark);
        self.bind_label(skip);
        Ok(())
    }

    fn emit_iter_close_on_throw(
        &mut self,
        iter: &IterState,
        error_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let rethrow = self.new_label();
        self.emit_jmp_if_true_label(iter.done, rethrow, span);
        let try_start = self.new_label();
        let try_end = self.new_label();
        let swallow = self.new_label();
        let dummy = self.alloc_hidden_local(span)?;
        self.bind_label(try_start);
        let return_atom = self.atoms.intern("return");
        let ret = self.alloc_temp(span)?;
        self.emit_get_prop_atom(ret, iter.iter, return_atom, span)?;
        let skip_call = self.new_label();
        self.emit_ext_nullish_jump(ExtOp::JmpIfNullish, ret, skip_call, span);
        let result = self.alloc_temp(span)?;
        self.call0_into(ret, iter.iter, result, span)?;
        self.bind_label(skip_call);
        self.bind_label(try_end);
        self.ctx_mut().handlers_pending.push(PendingHandler {
            try_start,
            try_end,
            handler: swallow,
            catch_reg: dummy,
            is_finally: false,
        });
        self.emit_bool(true, iter.done, span);
        self.emit_jmp_label(rethrow, span);
        self.bind_label(swallow);
        self.bind_label(rethrow);
        self.emit_ext(ExtOp::Throw, error_reg as u16, 0, span);
        self.free_temps(mark);
        Ok(())
    }

    fn collect_iter_rest(
        &mut self,
        array: u8,
        iter: &IterState,
        span: Span,
    ) -> Result<(), JsError> {
        let loop_label = self.new_label();
        let done = self.new_label();
        self.bind_label(loop_label);
        let mark = self.temp_mark();
        let val = self.alloc_temp(span)?;
        self.emit_iter_step(iter, val, span)?;
        self.emit_jmp_if_true_label(iter.done, done, span);
        self.emit_array_push(array, val, span)?;
        self.free_temps(mark);
        self.emit_jmp_label(loop_label, span);
        self.bind_label(done);
        Ok(())
    }

    fn emit_array_push(&mut self, array: u8, val: u8, span: Span) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let win = self.alloc_temps(3, span)?;
        let atom = self.atom_push;
        if let Some(slot) = self.ic_slot(atom) {
            self.emit_abc(Opcode::GetPropIc, win, array, slot, span);
        } else {
            let key = self.alloc_temp(span)?;
            self.emit_atom_key_const(atom, key, span)?;
            self.emit_abc(Opcode::GetElem, win, array, key, span);
        }
        self.emit_mov(win + 1, array, span);
        self.emit_mov(win + 2, val, span);
        self.emit_abc(Opcode::Call, win, 1, 0, span);
        self.free_temps(mark);
        Ok(())
    }

    fn bind_object_pattern(
        &mut self,
        props: Range,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        self.emit_require_object_coercible(value_reg, span)?;
        let arena = self.arena;
        let entries = arena.pat_props(props);
        let mut excluded: SmallVec<[ExcludedKey; 4]> = SmallVec::new();
        for prop in entries {
            match prop {
                PatProp::KeyValue { key, value } => {
                    let (key, value) = (*key, *value);
                    let key = self.resolve_prop_key(key, span)?;
                    excluded.push(key);
                    let mark = self.temp_mark();
                    let out = self.alloc_temp(span)?;
                    self.get_keyed_value(out, value_reg, key, span)?;
                    self.bind_pattern_from_reg(value, out, span)?;
                    self.free_temps(mark);
                }
                PatProp::Shorthand { name, init } => {
                    let (name, init) = (*name, *init);
                    let key = ExcludedKey::Atom(name);
                    excluded.push(key);
                    let mark = self.temp_mark();
                    let out = self.alloc_temp(span)?;
                    self.get_keyed_value(out, value_reg, key, span)?;
                    if !init.is_none() {
                        self.emit_default_if_undefined(init, out, Some(name), span)?;
                    }
                    self.store_name(name, out, span)?;
                    self.free_temps(mark);
                }
                PatProp::Rest(rest) => {
                    let rest = *rest;
                    let rest_obj = self.emit_object_rest(value_reg, &excluded, span)?;
                    self.bind_pattern_from_reg(rest, rest_obj, span)?;
                }
            }
        }
        Ok(())
    }

    /// Destructuring assignment to an Array/Object expression target.
    pub(crate) fn assign_destructure_expr(
        &mut self,
        target: ExprId,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        if self.call_target_throws(target, span)? {
            return Ok(());
        }
        let node_kind = &self.arena.expr(target).kind;
        match node_kind {
            ExprKind::Array { elems } => {
                let elems = *elems;
                self.assign_array_pattern(elems, value_reg, span)
            }
            ExprKind::Object { props } => {
                let props = *props;
                self.assign_object_pattern(props, value_reg, span)
            }
            _ => self.assign_target_value(target, value_reg, span),
        }
    }

    fn is_pattern_target(&self, target: ExprId) -> bool {
        matches!(
            self.arena.expr(unwrap_paren(self.arena, target)).kind,
            ExprKind::Array { .. } | ExprKind::Object { .. }
        )
    }

    fn assign_array_pattern(
        &mut self,
        elems: Range,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let items: Vec<Option<ExprId>> = self
            .arena
            .array_elems(elems)
            .iter()
            .map(|e| match e {
                ArrayElem::Hole => None,
                ArrayElem::Expr(expr) => Some(*expr),
            })
            .collect();
        let iter = self.emit_get_iterator(value_reg, span)?;
        let handler = self.emit_iter_open(span)?;
        for item in items {
            let mark = self.temp_mark();
            let val = self.alloc_temp(span)?;
            let Some(elem) = item else {
                self.emit_iter_step(&iter, val, span)?;
                self.free_temps(mark);
                continue;
            };
            if let ExprKind::Spread { arg } = self.arena.expr(elem).kind {
                let array = self.alloc_temp(span)?;
                self.emit_ext(ExtOp::NewArray, array as u16, 0, span);
                let lv = if self.is_pattern_target(arg) {
                    None
                } else {
                    Some(self.prepare_lvalue(arg, span, false)?)
                };
                self.collect_iter_rest(array, &iter, span)?;
                match lv {
                    Some(lv) => self.store_lvalue(&lv, array, span)?,
                    None => self.assign_target_value(arg, array, span)?,
                }
                self.free_temps(mark);
                break;
            }
            let (target, default_init) = if let ExprKind::Assign {
                op: AssignOp::Assign,
                target,
                value,
            } = self.arena.expr(elem).kind
            {
                (target, Some(value))
            } else {
                (elem, None)
            };
            let inferred = match self.arena.expr(target).kind {
                ExprKind::Identifier(atom) => Some(atom),
                _ => None,
            };
            let lv = if self.is_pattern_target(target) {
                None
            } else {
                Some(self.prepare_lvalue(target, span, false)?)
            };
            self.emit_iter_step(&iter, val, span)?;
            if let Some(init) = default_init {
                self.emit_default_if_undefined(init, val, inferred, span)?;
            }
            match lv {
                Some(lv) => self.store_lvalue(&lv, val, span)?,
                None => self.assign_target_value(target, val, span)?,
            }
            self.free_temps(mark);
        }
        self.emit_iter_guard(&iter, handler, span)
    }

    fn assign_object_pattern(
        &mut self,
        props: Range,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        self.emit_require_object_coercible(value_reg, span)?;
        let arena = self.arena;
        let entries = arena.prop_items(props);
        let mut excluded: SmallVec<[ExcludedKey; 4]> = SmallVec::new();
        for &prop_id in entries {
            self.assign_prop_item(prop_id, value_reg, &mut excluded, span)?;
        }
        Ok(())
    }

    fn assign_prop_item(
        &mut self,
        prop_id: PropId,
        value_reg: u8,
        excluded: &mut SmallVec<[ExcludedKey; 4]>,
        span: Span,
    ) -> Result<(), JsError> {
        enum Action {
            Value(PropKey, ExprId),
            Cover(Atom, ExprId),
            Spread(ExprId),
            Skip,
        }
        let action = match &self.arena.props[prop_id.0 as usize] {
            PropAst::Init { key, value, .. } => Action::Value(*key, *value),
            PropAst::CoverInitialized { name, init } => Action::Cover(*name, *init),
            PropAst::Spread { arg } => Action::Spread(*arg),
            PropAst::Method { .. } => Action::Skip,
        };
        match action {
            Action::Value(key, value) => {
                let key = self.resolve_prop_key(key, span)?;
                excluded.push(key);
                let (target, default_init) = if let ExprKind::Assign {
                    op: AssignOp::Assign,
                    target,
                    value: init,
                } = self.arena.expr(value).kind
                {
                    (target, Some(init))
                } else {
                    (value, None)
                };
                let inferred = match self.arena.expr(target).kind {
                    ExprKind::Identifier(atom) => Some(atom),
                    _ => None,
                };
                let mark = self.temp_mark();
                let lv = if self.is_pattern_target(target) {
                    None
                } else {
                    Some(self.prepare_lvalue(target, span, false)?)
                };
                let val = self.alloc_temp(span)?;
                self.get_keyed_value(val, value_reg, key, span)?;
                if let Some(init) = default_init {
                    self.emit_default_if_undefined(init, val, inferred, span)?;
                }
                match lv {
                    Some(lv) => self.store_lvalue(&lv, val, span)?,
                    None => self.assign_target_value(target, val, span)?,
                }
                self.free_temps(mark);
                Ok(())
            }
            Action::Cover(name, init) => {
                let key = ExcludedKey::Atom(name);
                excluded.push(key);
                let mark = self.temp_mark();
                let val = self.alloc_temp(span)?;
                self.get_keyed_value(val, value_reg, key, span)?;
                self.emit_default_if_undefined(init, val, Some(name), span)?;
                self.store_name(name, val, span)?;
                self.free_temps(mark);
                Ok(())
            }
            Action::Spread(arg) => {
                let mark = self.temp_mark();
                let lv = if self.is_pattern_target(arg) {
                    None
                } else {
                    Some(self.prepare_lvalue(arg, span, false)?)
                };
                let rest = self.emit_object_rest(value_reg, excluded, span)?;
                match lv {
                    Some(lv) => self.store_lvalue(&lv, rest, span)?,
                    None => self.assign_target_value(arg, rest, span)?,
                }
                self.free_temps(mark);
                Ok(())
            }
            Action::Skip => Ok(()),
        }
    }

    fn assign_target_value(
        &mut self,
        target: ExprId,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let kind = &self.arena.expr(target).kind;
        if matches!(kind, ExprKind::Array { .. } | ExprKind::Object { .. }) {
            return self.assign_destructure_expr(target, value_reg, span);
        }
        self.assign_target_from_reg(target, value_reg, span)
    }
}

impl<'a> Compiler<'a> {
    // Direct register writes bypass the checks in prepare_lvalue and store_lvalue.
    // A rejected write must still evaluate the RHS without clobbering the binding.
    pub(crate) fn writable_local(&mut self, target: ExprId) -> Result<Option<u8>, JsError> {
        let node = self.arena.expr(target);
        let ExprKind::Identifier(atom) = node.kind else {
            return Ok(None);
        };
        let Resolved::Local {
            reg,
            kind,
            init_pos,
            needs_tdz,
        } = self.resolve_name(atom)?
        else {
            return Ok(None);
        };
        if matches!(kind, BindingKind::Const | BindingKind::FunctionName)
            || (needs_tdz && node.span.start < init_pos)
        {
            return Ok(None);
        }
        Ok(Some(reg))
    }

    pub(crate) fn emit_assign(
        &mut self,
        dst: u8,
        op: AssignOp,
        target: ExprId,
        value: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let raw_target = target;
        let inferred = match self.arena.expr(raw_target).kind {
            ExprKind::Identifier(atom) => Some(atom),
            _ => None,
        };
        let target = unwrap_paren(self.arena, target);
        if self.call_target_throws(target, span)? {
            return Ok(());
        }
        if let ExprKind::Member {
            object, property, ..
        } = self.arena.expr(target).kind
            && matches!(self.arena.expr(object).kind, ExprKind::Super)
        {
            return self.emit_super_assign(dst, op, property, value, span);
        }
        if matches!(
            self.arena.expr(target).kind,
            ExprKind::Array { .. } | ExprKind::Object { .. }
        ) {
            let mark = self.temp_mark();
            let tmp = self.alloc_temp(span)?;
            self.compile_expr_to(value, tmp)?;
            let result = self.assign_destructure_expr(target, tmp, span);
            if result.is_ok() {
                self.emit_mov(dst, tmp, span);
            }
            self.free_temps(mark);
            return result;
        }
        if op == AssignOp::Assign {
            return self.emit_plain_assign(dst, target, value, inferred, span);
        }
        if matches!(op, AssignOp::And | AssignOp::Or | AssignOp::Nullish) {
            return self.emit_logical_assign(dst, op, raw_target, value, span);
        }
        let binary = compound_binary(op).ok_or_else(|| {
            JsError::new(
                crate::error::ErrorKind::InternalError,
                "unsupported compound assignment",
            )
        })?;
        if let Some(reg) = self.writable_local(target)? {
            if let Some(imm) = self.add_imm(binary, value) {
                self.emit_abci(Opcode::AddIntImm, reg, reg, imm, span);
                self.emit_mov(dst, reg, span);
                return Ok(());
            }
            self.compile_local_compound((target, reg), binary, value, span)?;
            self.emit_mov(dst, reg, span);
            return Ok(());
        }
        let mark = self.temp_mark();
        let lv = self.prepare_lvalue(target, span, false)?;
        let old = self.alloc_temp(span)?;
        self.load_lvalue(&lv, old, span)?;
        let right = self.operand_reg(value)?.0;
        let new_reg = self.alloc_temp(span)?;
        self.emit_binary_regs(new_reg, binary, old, right, span);
        self.store_lvalue(&lv, new_reg, span)?;
        self.emit_mov(dst, new_reg, span);
        self.free_temps(mark);
        Ok(())
    }

    pub(crate) fn emit_discard_assign(
        &mut self,
        target: ExprId,
        op: AssignOp,
        value: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let raw_target = target;
        let target = unwrap_paren(self.arena, target);
        if self.call_target_throws(target, span)? {
            return Ok(());
        }
        if let ExprKind::Member {
            object, property, ..
        } = self.arena.expr(target).kind
            && matches!(self.arena.expr(object).kind, ExprKind::Super)
        {
            let mark = self.temp_mark();
            let tmp = self.alloc_temp(span)?;
            let result = self.emit_super_assign(tmp, op, property, value, span);
            self.free_temps(mark);
            return result;
        }
        if matches!(
            self.arena.expr(target).kind,
            ExprKind::Array { .. } | ExprKind::Object { .. }
        ) {
            let mark = self.temp_mark();
            let tmp = self.alloc_temp(span)?;
            self.compile_expr_to(value, tmp)?;
            let result = self.assign_destructure_expr(target, tmp, span);
            self.free_temps(mark);
            return result;
        }
        if let ExprKind::Identifier(atom) = self.arena.expr(target).kind
            && let Some(reg) = self.writable_local(target)?
        {
            if op == AssignOp::Assign {
                let name = (matches!(self.arena.expr(raw_target).kind, ExprKind::Identifier(_))
                    && self.is_anonymous_function_definition(value))
                .then_some(atom);
                return self.compile_local_store(value, reg, name, span);
            }
            if matches!(op, AssignOp::And | AssignOp::Or | AssignOp::Nullish) {
                let mark = self.temp_mark();
                let tmp = self.alloc_temp(span)?;
                let result = self.emit_logical_assign(tmp, op, raw_target, value, span);
                self.free_temps(mark);
                return result;
            }
            if let Some(binary) = compound_binary(op) {
                if let Some(imm) = self.add_imm(binary, value) {
                    self.emit_abci(Opcode::AddIntImm, reg, reg, imm, span);
                    return Ok(());
                }
                return self.compile_local_compound((target, reg), binary, value, span);
            }
        }
        if op == AssignOp::Assign && matches!(self.arena.expr(target).kind, ExprKind::Identifier(_))
        {
            let inferred = match self.arena.expr(raw_target).kind {
                ExprKind::Identifier(atom) => Some(atom),
                _ => None,
            };
            let mark = self.temp_mark();
            let tmp = self.alloc_temp(span)?;
            let result = self.emit_plain_assign(tmp, target, value, inferred, span);
            self.free_temps(mark);
            return result;
        }
        if op == AssignOp::Assign {
            let mark = self.temp_mark();
            let inert = self.is_inert(value)?;
            let lv = self.prepare_lvalue(target, span, inert)?;
            let result = match self.try_direct_local(value)? {
                Some(reg) => self.store_lvalue(&lv, reg, span),
                None => {
                    let tmp = self.alloc_temp(span)?;
                    let compiled = self.compile_expr_to(value, tmp);
                    if compiled.is_ok() {
                        self.store_lvalue(&lv, tmp, span)
                    } else {
                        compiled
                    }
                }
            };
            self.free_temps(mark);
            return result;
        }
        let mark = self.temp_mark();
        let dst = self.alloc_temp(span)?;
        let result = self.emit_assign(dst, op, raw_target, value, span);
        self.free_temps(mark);
        result
    }

    fn assign_local(
        &mut self,
        dst: u8,
        at: u32,
        value: ExprId,
        name: Option<Atom>,
        (reg, kind, init_pos, needs_tdz): (u8, BindingKind, u32, bool),
        span: Span,
    ) -> Result<(), JsError> {
        let unready = needs_tdz && kind.has_tdz() && at < init_pos;
        let immutable = kind == BindingKind::Const || kind == BindingKind::FunctionName;
        if unready || immutable {
            // In `let x = (x = 1)`, dst is the binding that the check must still see.
            let mark = self.temp_mark();
            let tmp = self.alloc_temp(span)?;
            self.compile_expr_to(value, tmp)?;
            if unready {
                self.emit_check_tdz(reg, span);
            }
            if kind == BindingKind::Const
                || (kind == BindingKind::FunctionName && self.ctx().strict)
            {
                self.emit_raise_type_error(span)?;
            } else if kind == BindingKind::FunctionName {
                self.emit_mov(dst, tmp, span);
            } else {
                if let Some(name) = name {
                    self.emit_define_function_name(tmp, name, span)?;
                }
                self.emit_mov(reg, tmp, span);
                self.emit_mov(dst, tmp, span);
            }
            self.free_temps(mark);
            return Ok(());
        }
        self.compile_local_store(value, reg, name, span)?;
        self.emit_mov(dst, reg, span);
        Ok(())
    }

    fn store_checked(
        &mut self,
        atom: Atom,
        at: u32,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        match self.resolve_static(atom)? {
            Resolved::Local {
                reg,
                kind,
                init_pos,
                needs_tdz,
            } => {
                if needs_tdz && kind.has_tdz() && at < init_pos {
                    self.emit_check_tdz(reg, span);
                }
                if kind == BindingKind::Const
                    || (kind == BindingKind::FunctionName && self.ctx().strict)
                {
                    return self.emit_raise_type_error(span);
                }
                if kind == BindingKind::FunctionName {
                    return Ok(());
                }
                self.emit_mov(reg, value_reg, span);
            }
            Resolved::WideLocal {
                slot,
                kind,
                init_pos,
                needs_tdz,
            } => {
                self.check_wide_local_tdz(slot, kind, init_pos, needs_tdz, at, span)?;
                if kind == BindingKind::Const
                    || (kind == BindingKind::FunctionName && self.ctx().strict)
                {
                    return self.emit_raise_type_error(span);
                }
                if kind == BindingKind::FunctionName {
                    return Ok(());
                }
                self.emit_set_wide_local(value_reg, slot, span);
            }
            Resolved::Upval {
                index,
                kind,
                init_pos,
                needs_tdz,
            } => {
                if needs_tdz && kind.has_tdz() && at < init_pos {
                    self.emit_check_upval_tdz(index, span)?;
                }
                if kind == BindingKind::Const
                    || (kind == BindingKind::FunctionName && self.ctx().strict)
                {
                    return self.emit_raise_type_error(span);
                }
                if kind == BindingKind::FunctionName {
                    return Ok(());
                }
                self.emit_abx(Opcode::SetUpval, value_reg, index, span);
            }
            Resolved::Global => {
                if self.global_lexical_tdz(atom, at) {
                    return self.emit_throw_reference_error(span);
                }
                let immutable = self.lookup_binding_info(atom).map_or(
                    crate::compiler::expr::ImmutableAssign::Mutable,
                    |binding| match binding.kind {
                        BindingKind::Const => crate::compiler::expr::ImmutableAssign::Const,
                        BindingKind::FunctionName => {
                            crate::compiler::expr::ImmutableAssign::FunctionName
                        }
                        _ => crate::compiler::expr::ImmutableAssign::Mutable,
                    },
                );
                if immutable == crate::compiler::expr::ImmutableAssign::Const
                    || (immutable == crate::compiler::expr::ImmutableAssign::FunctionName
                        && self.ctx().strict)
                {
                    return self.emit_raise_type_error(span);
                }
                if immutable == crate::compiler::expr::ImmutableAssign::FunctionName {
                    return Ok(());
                }
                let atom_idx = self.chunk_atom_idx(atom)?;
                self.emit_ext(ExtOp::SetGlobalIc, value_reg as u16, atom_idx as u32, span);
            }
            Resolved::Dynamic { .. } => {
                return Err(JsError::new(
                    crate::error::ErrorKind::InternalError,
                    "checked store resolved dynamically",
                ));
            }
        }
        Ok(())
    }

    fn emit_plain_assign(
        &mut self,
        dst: u8,
        target: ExprId,
        value: ExprId,
        inferred: Option<Atom>,
        span: Span,
    ) -> Result<(), JsError> {
        let name = inferred.filter(|_| self.is_anonymous_function_definition(value));
        if let ExprKind::Identifier(atom) = self.arena.expr(target).kind {
            let at = self.arena.expr(target).span.start;
            let resolved = self.resolve_name(atom)?;
            if let Resolved::Local {
                reg,
                kind,
                init_pos,
                needs_tdz,
            } = resolved
            {
                return self.assign_local(
                    dst,
                    at,
                    value,
                    name,
                    (reg, kind, init_pos, needs_tdz),
                    span,
                );
            }
            let mark = self.temp_mark();
            let scope = match resolved {
                Resolved::Dynamic { depth } => {
                    let scope = self.alloc_temp(span)?;
                    self.emit_find_scope(atom, depth, scope, span)?;
                    Some(scope)
                }
                _ => None,
            };
            self.compile_expr_to(value, dst)?;
            if let Some(name) = name {
                self.emit_define_function_name(dst, name, span)?;
            }
            let result = match scope {
                Some(scope) => self.emit_scope_branch(
                    scope,
                    span,
                    |this| this.emit_scope_set(dst, scope, atom, span),
                    |this| this.store_checked(atom, at, dst, span),
                ),
                None => self.store_checked(atom, at, dst, span),
            };
            self.free_temps(mark);
            return result;
        }
        let mark = self.temp_mark();
        let inert = self.is_inert(value)?;
        let lv = self.prepare_lvalue(target, span, inert)?;
        let result = self.compile_expr_to(value, dst);
        if result.is_ok() {
            if let Some(name) = name {
                self.emit_define_function_name(dst, name, span)?;
            }
            self.store_lvalue(&lv, dst, span)?;
        }
        self.free_temps(mark);
        result
    }

    fn emit_logical_assign(
        &mut self,
        dst: u8,
        op: AssignOp,
        target: ExprId,
        value: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let end = self.new_label();
        let mark = self.temp_mark();
        let lv = self.prepare_lvalue(unwrap_paren(self.arena, target), span, false)?;
        self.load_lvalue(&lv, dst, span)?;
        match op {
            AssignOp::And => self.emit_jmp_if_false_label(dst, end, span),
            AssignOp::Or => self.emit_jmp_if_true_label(dst, end, span),
            _ => self.emit_ext_nullish_jump(ExtOp::JmpIfNotNullish, dst, end, span),
        }
        self.compile_expr_to(value, dst)?;
        if let ExprKind::Identifier(atom) = self.arena.expr(target).kind
            && self.is_anonymous_function_definition(value)
        {
            self.emit_define_function_name(dst, atom, span)?;
        }
        self.store_lvalue(&lv, dst, span)?;
        self.bind_label(end);
        self.free_temps(mark);
        Ok(())
    }

    pub(crate) fn emit_atom_key_const(
        &mut self,
        atom: Atom,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let text = self.atoms.resolve(atom).unwrap_or("");
        let mut units: SmallVec<[u16; 32]> = SmallVec::new();
        units.extend(text.encode_utf16());
        let value = self.string_const_value(&units);
        self.emit_const_value(dst, value, span)
    }
}
