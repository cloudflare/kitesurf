// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lowering for sync `for of` and async `for await` iterator loops.

use crate::atom::Atom;
use crate::builtins::symbol::{SYMBOL_ASYNC_ITERATOR, SYMBOL_ITERATOR};
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::expr::unwrap_paren;
use crate::compiler::scope::{BindingKind, pattern_names, NameList};
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::{
    ExprId, ExprKind, ForHead, MemberProp, PatKind, PropAst, PropKey, StmtId, VarKind,
};
use crate::value::Value;

use super::stmt_using::collect_using_range_entries;
use super::{BlockExit, Ctx, R, STATE_NORMAL, STATE_THROW, lexical_binding_kind, lexical_for_head};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum IterKind {
    Sync,
    Await,
}

impl<'a> Compiler<'a> {
    #[allow(clippy::too_many_arguments)]
    #[optimize(size)]
    pub(super) fn compile_for_head(
        &mut self,
        kind: IterKind,
        left: &ForHead,
        right: ExprId,
        body: StmtId,
        labels: &[Atom],
        span: Span,
        ctx: &mut Ctx,
    ) -> R {
        let obj = self.alloc_hidden_local(span)?;
        let method = if kind == IterKind::Sync {
            self.iter_method_call(right)
        } else {
            None
        };
        let rhs = method.map_or(right, |(recv, _, _)| recv);
        let kept_args =
            kind == IterKind::Sync && method.is_none() && self.kept_arguments_reg(right).is_some();
        self.compile_for_rhs(left, rhs, obj, span)?;
        let (scope_exit, resets) = self.enter_for_head_scope(left, span)?;
        let per_iteration = scope_exit
            .as_ref()
            .map(|exit| (exit.scope_idx, exit.start_reg));
        let result = self.compile_for_iter_body(
            kind,
            left,
            (obj, self.arena.expr(right).span),
            method.map(|(_, atom, mode)| (atom, mode)),
            kept_args,
            body,
            labels,
            span,
            ctx,
            per_iteration,
            &resets,
        );
        if let Some(exit) = scope_exit {
            self.leave_lexical_scope(exit, span);
        }
        result
    }

    /// Compiles the RHS of a for head inside its TDZ scope, then restores the local allocators.
    #[optimize(size)]
    pub(super) fn compile_for_rhs(
        &mut self,
        left: &ForHead,
        right: ExprId,
        dst: u8,
        span: Span,
    ) -> R {
        let saved_locals = self.ctx().locals_next;
        let saved_wide = self.ctx().wide_locals_next;
        let tdz_exit = if let Some((kind, decls)) = lexical_for_head(left) {
            let start = self.ctx().locals_next as u8;
            let scope_idx = self.push_scope_frame(start);
            let binding_kind = lexical_binding_kind(kind);
            let arena = self.arena;
            for decl in arena.declarators(decls) {
                let pat = decl.pat;
                let mut names = NameList::new();
                pattern_names(arena, pat, &mut names);
                for &(atom, _) in &names {
                    let (reg, wide) = self.alloc_local_slot(span)?;
                    self.bind_local_slot(atom, binding_kind, reg, wide, u32::MAX, true, false)?;
                    self.emit_reset_local(reg, wide, span)?;
                }
            }
            Some(BlockExit {
                scope_idx,
                start_reg: start,
            })
        } else {
            None
        };
        let result = self.compile_expr_to(right, dst);
        if let Some(exit) = tdz_exit {
            self.leave_lexical_scope(exit, span);
        }
        self.restore_locals(saved_locals, saved_wide);
        result
    }

    #[allow(clippy::too_many_arguments)]
    #[optimize(size)]
    fn compile_for_iter_body(
        &mut self,
        kind: IterKind,
        left: &ForHead,
        (obj, obj_span): (u8, Span),
        method: Option<(Atom, u8)>,
        kept_args: bool,
        body: StmtId,
        labels: &[Atom],
        span: Span,
        ctx: &mut Ctx,
        per_iteration: Option<(usize, u8)>,
        resets: &smallvec::SmallVec<[(u8, Option<u16>); 4]>,
    ) -> R {
        let entries = match left {
            ForHead::Var(kind, decls) => collect_using_range_entries(self.arena, *kind, *decls),
            _ => Vec::new(),
        };
        let using = if entries.is_empty() {
            None
        } else {
            Some(self.prepare_using_scope(ctx, &entries, span)?)
        };
        let iter = self.alloc_hidden_locals(3, span)?;
        let (next, exhausted) = (iter + 1, iter + 2);
        self.emit_bool(false, exhausted, span);
        match kind {
            IterKind::Sync => match method {
                Some((atom, mode)) => {
                    self.emit_sync_iter_open_method(obj, iter, next, atom, mode, obj_span)?;
                }
                None => {
                    let mode = if kept_args { 4 } else { 0 };
                    self.emit_sync_iter_open_with_mode(obj, iter, next, mode, obj_span)?;
                }
            },
            IterKind::Await => {
                let mark = self.temp_mark();
                let method = self.alloc_temp(obj_span)?;
                let sync_init = self.new_label();
                let ready = self.new_label();
                self.emit_iter_jump(ExtOp::AsyncIterOpen, obj, iter, ready, obj_span);
                self.emit_symbol_prop(method, obj, SYMBOL_ASYNC_ITERATOR, obj_span)?;
                self.emit_ext_nullish_jump(ExtOp::JmpIfNullish, method, sync_init, obj_span);
                self.emit_call_zero(iter, method, obj, obj_span)?;
                self.emit_check_object(iter, CHECK_ASYNC_ITERATOR, obj_span);
                let next_atom = self.atoms.intern("next");
                self.emit_get_prop_atom(next, iter, next_atom, obj_span)?;
                self.emit_jmp_label(ready, obj_span);
                self.bind_label(sync_init);
                self.emit_symbol_prop(method, obj, SYMBOL_ITERATOR, obj_span)?;
                let present = self.new_label();
                self.emit_ext_nullish_jump(ExtOp::JmpIfNotNullish, method, present, obj_span);
                self.emit_throw_known(KnownError::NotAsyncIterable, obj, obj_span);
                self.bind_label(present);
                self.emit_call_zero(iter, method, obj, obj_span)?;
                self.emit_check_object(iter, CHECK_ITERATOR, obj_span);
                self.emit_get_prop_atom(next, iter, next_atom, obj_span)?;
                let call_mark = self.temp_mark();
                let base = self.alloc_temps(4, obj_span)?;
                self.emit_load_named_global(base, "\0ks_async_from_sync_create", obj_span)?;
                self.emit_undefined(base + 1, obj_span);
                self.emit_mov(base + 2, iter, obj_span);
                self.emit_mov(base + 3, next, obj_span);
                self.emit_abc(Opcode::Call, base, 2, 0, obj_span.point());
                self.emit_mov(method, base, obj_span);
                self.free_temps(call_mark);
                self.emit_mov(iter, method, obj_span);
                self.emit_get_prop_atom(next, iter, next_atom, obj_span)?;
                self.bind_label(ready);
                self.free_temps(mark);
            }
        }

        let loop_label = self.new_label();
        let cont_label = self.new_label();
        let break_label = self.new_label();
        let loop_exit = self.new_label();
        let state_reg = self.alloc_hidden_local(span)?;
        let value_reg = self.alloc_hidden_local(span)?;
        let throw_reg = self.alloc_hidden_local(span)?;
        self.emit_number(state_reg, f64::from(STATE_NORMAL), span)?;
        let try_start = self.new_label();
        let try_end = self.new_label();
        let trap_label = self.new_label();
        let finally_label = self.new_label();
        self.push_finalizer(ctx, state_reg, value_reg, finally_label);
        self.push_handler(try_start, try_end, trap_label, throw_reg);

        let pair_target = (kind == IterKind::Sync)
            .then(|| self.simple_pair_target(left))
            .flatten();
        let pair_ready = pair_target.map(|_| self.new_label());
        let ident_target = self.simple_ident_target(left);
        self.bind_label(loop_label);
        self.reset_prepared_using(using.as_deref(), span);
        let iter_mark = self.temp_mark();
        let val = match ident_target {
            Some(reg) => reg,
            None => self.alloc_temp(span)?,
        };
        let stepped = self.new_label();
        if let (Some(pair_reg), Some(ready)) = (pair_target, pair_ready) {
            self.emit_iter_jump(ExtOp::IterStepPair, pair_reg, iter, ready, span);
            self.emit_jmp_if_true_label(exhausted, loop_exit, span);
        }
        if kind == IterKind::Sync {
            self.emit_iter_jump(ExtOp::IterStep, val, iter, stepped, span);
        } else {
            self.emit_iter_jump(ExtOp::AsyncIterStep, val, iter, stepped, span);
        }
        let result = {
            let base = self.alloc_temps(2, span)?;
            self.emit_mov(base, next, span);
            self.emit_mov(base + 1, iter, span);
            let call_flag = if kind == IterKind::Sync {
                CALL_ITER_NEXT
            } else {
                0
            };
            self.emit_abc(Opcode::Call, base, 0, call_flag, span.point());
            if kind == IterKind::Await {
                self.emit_await_op(base, base, span);
            }
            base
        };
        self.emit_check_object(result, CHECK_STEP_RESULT, span);
        let done_reg = self.alloc_temp(span)?;
        let done_atom = self.atoms.intern("done");
        self.emit_get_prop_atom(done_reg, result, done_atom, span)?;
        let not_done = self.new_label();
        self.emit_jmp_if_false_label(done_reg, not_done, span);
        self.emit_bool(true, exhausted, span);
        self.emit_jmp_label(loop_exit, span);
        self.bind_label(not_done);
        let value_atom = self.atoms.intern("value");
        self.emit_get_prop_atom(val, result, value_atom, span)?;
        self.bind_label(stepped);
        self.emit_jmp_if_true_label(exhausted, loop_exit, span);
        // An error from the iterator itself must not call its return method.
        self.bind_label(try_start);

        let assigned = if ident_target.is_some() {
            Ok(())
        } else {
            for &(reg, wide) in resets {
                self.emit_reset_local(reg, wide, span)?;
            }
            match left {
                ForHead::Var(kind, decls) => {
                    if let Some(decl) = self.arena.declarators(*decls).first() {
                        if kind.is_using() {
                            self.emit_using_head_binding(ctx, decl.pat, val, span)
                        } else {
                            let span = self.arena.pat(decl.pat).span;
                            self.bind_pattern_from_reg(decl.pat, val, span)
                        }
                    } else {
                        Ok(())
                    }
                }
                ForHead::Expr(expr) => {
                    self.assign_destructure_expr(unwrap_paren(self.arena, *expr), val, span)
                }
            }
        };
        self.free_temps(iter_mark);
        if let Err(err) = assigned {
            self.pop_finalizer(ctx);
            return Err(err);
        }
        if let Some(ready) = pair_ready {
            self.bind_label(ready);
        }
        self.push_loop_targets(labels, break_label, cont_label);
        let body_locals = self.ctx().locals_next;
        let body_wide = self.ctx().wide_locals_next;
        let capture_base = self.ctx().capture_events;
        let body_result = self.compile_for_body_with_using(ctx, body, using.is_some(), span);
        self.pop_loop_targets(labels);
        if let Err(err) = body_result {
            self.pop_finalizer(ctx);
            return Err(err);
        }
        self.bind_label(cont_label);
        if let Some((scope_idx, start_reg)) = per_iteration {
            self.emit_scope_close_if_captured(scope_idx, start_reg, span);
        }
        self.emit_jmp_label(loop_label, span);
        self.bind_label(break_label);
        self.bind_label(try_end);
        self.emit_jmp_label(finally_label, span);

        self.bind_label(trap_label);
        self.emit_mov(value_reg, throw_reg, span);
        self.emit_number(state_reg, f64::from(STATE_THROW), span)?;
        self.emit_jmp_label(finally_label, span);

        let frame = self.pop_finalizer(ctx).expect("for-of finalizer frame");
        self.bind_label(finally_label);
        if self.ctx().capture_events != capture_base {
            self.close_upvalues_from(body_locals, body_wide, span);
        }
        let skip_close = self.new_label();
        self.emit_jmp_if_true_label(exhausted, skip_close, span);
        self.emit_iterator_close(kind == IterKind::Await, iter, state_reg, value_reg, span)?;
        self.bind_label(skip_close);
        if let Some((scope_idx, start_reg)) = per_iteration {
            self.emit_scope_close_if_captured(scope_idx, start_reg, span);
        }
        self.emit_finalizer_dispatch(ctx, &frame, span)?;
        self.bind_label(loop_exit);
        Ok(())
    }

    /// Returns the register when `left` is `let`/`const x` in a plain local binding.
    /// Anything else (destructuring, wide, global, or dynamic) returns `None`.
    pub(super) fn simple_ident_target(&self, left: &ForHead) -> Option<u8> {
        let ForHead::Var(VarKind::Let | VarKind::Const, decls) = left else {
            return None;
        };
        let [decl] = self.arena.declarators(*decls) else {
            return None;
        };
        let PatKind::Ident(atom) = self.arena.pat(decl.pat).kind else {
            return None;
        };
        let bind = self.local_binding(atom)?;
        (!bind.global && bind.wide_slot.is_none()).then_some(bind.reg)
    }

    /// Returns the first register when `left` is `let`/`const [k, v]` in two adjacent locals.
    /// Anything else (defaults, holes, rest, nested, wide, or dynamic) returns `None`.
    fn simple_pair_target(&self, left: &ForHead) -> Option<u8> {
        let ForHead::Var(VarKind::Let | VarKind::Const, decls) = left else {
            return None;
        };
        let [decl] = self.arena.declarators(*decls) else {
            return None;
        };
        let PatKind::Array { elems } = self.arena.pat(decl.pat).kind else {
            return None;
        };
        let &[first, second] = self.arena.pat_items(elems) else {
            return None;
        };
        if first.is_none() || second.is_none() {
            return None;
        }
        let (PatKind::Ident(k), PatKind::Ident(v)) =
            (&self.arena.pat(first).kind, &self.arena.pat(second).kind)
        else {
            return None;
        };
        let (k_bind, v_bind) = (self.local_binding(*k)?, self.local_binding(*v)?);
        let plain = !k_bind.global
            && !v_bind.global
            && k_bind.wide_slot.is_none()
            && v_bind.wide_slot.is_none();
        (plain && v_bind.reg == k_bind.reg.checked_add(1)?).then_some(k_bind.reg)
    }

    fn iter_result_object_props(&self, expr: ExprId) -> Option<(ExprId, ExprId)> {
        let id = unwrap_paren(self.arena, expr);
        let ExprKind::Object { props } = self.arena.expr(id).kind else {
            return None;
        };
        let &[p0, p1] = self.arena.prop_items(props) else {
            return None;
        };
        let (val_expr, val_shorthand) = match &self.arena.props[p0.0 as usize] {
            PropAst::Init {
                key: PropKey::Ident(Atom::VALUE),
                value,
                shorthand,
            } => (*value, *shorthand),
            _ => return None,
        };
        let (done_expr, done_shorthand) = match &self.arena.props[p1.0 as usize] {
            PropAst::Init {
                key: PropKey::Ident(Atom::DONE),
                value,
                shorthand,
            } => (*value, *shorthand),
            _ => return None,
        };
        let anonymous = (!val_shorthand && self.is_anonymous_function_definition(val_expr))
            || (!done_shorthand && self.is_anonymous_function_definition(done_expr));
        (!anonymous).then_some((val_expr, done_expr))
    }

    fn compile_return_iter_object(
        &mut self,
        val_expr: ExprId,
        done_expr: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let val_reg = self.alloc_temp(span)?;
        self.compile_expr_to(val_expr, val_reg)?;
        let done_reg = if let Some(local) = self.try_direct_local(done_expr)? {
            local
        } else {
            let tmp = self.alloc_temp(span)?;
            self.compile_expr_to(done_expr, tmp)?;
            tmp
        };
        self.emit_abc(Opcode::Return, val_reg, done_reg, RETURN_ITER_RESULT, span);
        self.free_temps(mark);
        Ok(())
    }

    #[optimize(size)]
    pub(in crate::compiler) fn try_compile_return_iter_result(
        &mut self,
        expr: ExprId,
        span: Span,
    ) -> Result<bool, JsError> {
        if self.ctx().flags & (ChunkFlags::GENERATOR | ChunkFlags::ASYNC) != 0 {
            return Ok(false);
        }
        if let Some((val_expr, done_expr)) = self.iter_result_object_props(expr) {
            self.compile_return_iter_object(val_expr, done_expr, span)?;
            return Ok(true);
        }
        let id = unwrap_paren(self.arena, expr);
        if let ExprKind::Conditional {
            test,
            consequent,
            alternate,
        } = self.arena.expr(id).kind
            && let Some((cv, cd)) = self.iter_result_object_props(consequent)
            && let Some((av, ad)) = self.iter_result_object_props(alternate)
        {
            let mark = self.temp_mark();
            let cond = self.alloc_temp(span)?;
            self.compile_expr_to(test, cond)?;
            let alt_label = self.new_label();
            self.emit_jmp_if_false_label(cond, alt_label, span);
            self.free_temps(mark);
            self.compile_return_iter_object(cv, cd, span)?;
            self.bind_label(alt_label);
            self.compile_return_iter_object(av, ad, span)?;
            return Ok(true);
        }
        Ok(false)
    }

    fn kept_arguments_reg(&self, right: ExprId) -> Option<u8> {
        if self.ctx().kept_arguments == 0 {
            return None;
        }
        let inner = unwrap_paren(self.arena, right);
        let is_args = matches!(
            self.arena.expr(inner).kind,
            ExprKind::Identifier(atom) if atom == self.atom_arguments
        );
        let binding = self
            .local_binding(self.atom_arguments)
            .filter(|_| is_args)?;
        (binding.kind == BindingKind::Arguments).then_some(binding.reg)
    }

    fn iter_method_call(&self, right: ExprId) -> Option<(ExprId, Atom, u8)> {
        let id = unwrap_paren(self.arena, right);
        let ExprKind::Call {
            callee,
            args,
            optional: false,
        } = self.arena.expr(id).kind
        else {
            return None;
        };
        if !self.arena.expr_items(args).is_empty() {
            return None;
        }
        let callee = unwrap_paren(self.arena, callee);
        let ExprKind::Member {
            object,
            property: MemberProp::Ident(atom),
            optional: false,
        } = self.arena.expr(callee).kind
        else {
            return None;
        };
        if matches!(
            self.arena.expr(unwrap_paren(self.arena, object)).kind,
            ExprKind::Super
        ) {
            return None;
        }
        let mode = match self.atoms.resolve(atom)? {
            "keys" => 1,
            "values" => 2,
            "entries" => 3,
            _ => return None,
        };
        Some((object, atom, mode))
    }

    #[optimize(size)]
    pub(in crate::compiler) fn emit_sync_iter_open(
        &mut self,
        obj: u8,
        iter: u8,
        next: u8,
        span: Span,
    ) -> Result<(), JsError> {
        self.emit_sync_iter_open_with_mode(obj, iter, next, 0, span)
    }

    #[optimize(size)]
    fn emit_sync_iter_open_with_mode(
        &mut self,
        obj: u8,
        iter: u8,
        next: u8,
        mode: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let ready = self.new_label();
        let open_pc = self.ctx().code.len();
        self.emit_iter_jump(ExtOp::IterOpen, obj, iter, ready, span);
        if mode != 0 {
            self.ctx_mut().code[open_pc + 1] |= u32::from(mode) << 24;
        }
        let mark = self.temp_mark();
        let method = self.alloc_temp(span)?;
        self.emit_symbol_prop(method, obj, SYMBOL_ITERATOR, span)?;
        let call_mark = self.temp_mark();
        let base = self.alloc_temps(2, span)?;
        self.emit_mov(base, method, span);
        self.emit_mov(base + 1, obj, span);
        self.emit_abc(Opcode::Call, base, 0, CALL_ITERATOR_METHOD, span);
        self.emit_mov(iter, base, span);
        self.free_temps(call_mark);
        self.emit_check_object(iter, CHECK_ITERATOR, span);
        self.emit_get_prop_atom(next, iter, Atom::NEXT, span)?;
        self.free_temps(mark);
        self.bind_label(ready);
        Ok(())
    }

    #[optimize(size)]
    pub(in crate::compiler) fn emit_sync_iter_open_method(
        &mut self,
        obj: u8,
        iter: u8,
        next: u8,
        atom: Atom,
        mode: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let ready = self.new_label();
        let open_pc = self.ctx().code.len();
        self.emit_iter_jump(ExtOp::IterOpen, obj, iter, ready, span);
        self.ctx_mut().code[open_pc + 1] |= u32::from(mode) << 24;
        let mark = self.temp_mark();
        let method = self.alloc_temp(span)?;
        self.emit_get_prop_atom(method, obj, atom, span)?;
        let src = self.alloc_temp(span)?;
        self.emit_call_zero(src, method, obj, span)?;
        self.emit_symbol_prop(method, src, SYMBOL_ITERATOR, span)?;
        let call_mark = self.temp_mark();
        let base = self.alloc_temps(2, span)?;
        self.emit_mov(base, method, span);
        self.emit_mov(base + 1, src, span);
        self.emit_abc(Opcode::Call, base, 0, CALL_ITERATOR_METHOD, span);
        self.emit_mov(iter, base, span);
        self.free_temps(call_mark);
        self.emit_check_object(iter, CHECK_ITERATOR, span);
        self.emit_get_prop_atom(next, iter, Atom::NEXT, span)?;
        self.free_temps(mark);
        self.bind_label(ready);
        Ok(())
    }

    #[optimize(size)]
    pub(super) fn emit_symbol_prop(
        &mut self,
        dst: u8,
        object: u8,
        symbol: crate::value::SymbolId,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let key = self.alloc_temp(span)?;
        self.emit_const_value(key, Value::from_symbol(symbol), span)?;
        self.emit_abc(Opcode::GetElem, dst, object, key, span);
        self.free_temps(mark);
        Ok(())
    }

    /// Calls the iterator return method when present, optionally awaiting and checking it.
    #[optimize(size)]
    pub(in crate::compiler) fn emit_iterator_return_call(
        &mut self,
        iter: u8,
        ret: u8,
        is_async: bool,
        check_object: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let return_atom = self.atoms.intern("return");
        self.emit_get_prop_atom(ret, iter, return_atom, span)?;
        let skip_call = self.new_label();
        self.emit_ext_nullish_jump(ExtOp::JmpIfNullish, ret, skip_call, span);
        let result = self.alloc_temp(span)?;
        self.emit_call_zero(result, ret, iter, span)?;
        if is_async {
            self.emit_await_op(result, result, span);
        }
        if check_object {
            self.emit_check_object(result, CHECK_STEP_RESULT, span);
        }
        self.bind_label(skip_call);
        Ok(())
    }

    /// Closes the iterator, forwarding errors only for non-throw completions.
    #[optimize(size)]
    fn emit_iterator_close(
        &mut self,
        is_async: bool,
        iter: u8,
        state_reg: u8,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let try_start = self.new_label();
        let try_end = self.new_label();
        let trap = self.new_label();
        let done = self.new_label();
        if !is_async {
            self.emit_iter_jump(ExtOp::IterSkipClose, iter, iter, done, span);
        }
        let mark = self.temp_mark();
        let err_reg = self.alloc_temp(span)?;
        self.push_handler(try_start, try_end, trap, err_reg);
        self.bind_label(try_start);
        let ret = self.alloc_temp(span)?;
        self.emit_iterator_return_call(iter, ret, is_async, true, span)?;
        self.bind_label(try_end);
        self.emit_jmp_label(done, span);
        self.bind_label(trap);
        let keep = self.new_label();
        let expected = self.alloc_temp(span)?;
        let cmp = self.alloc_temp(span)?;
        self.emit_number(expected, f64::from(STATE_THROW), span)?;
        self.emit_abc(Opcode::StrictEq, cmp, state_reg, expected, span);
        self.emit_jmp_if_true_label(cmp, keep, span);
        self.emit_mov(value_reg, err_reg, span);
        self.emit_number(state_reg, f64::from(STATE_THROW), span)?;
        self.bind_label(keep);
        self.bind_label(done);
        self.free_temps(mark);
        Ok(())
    }

    #[optimize(size)]
    pub(in crate::compiler) fn emit_call_zero(
        &mut self,
        dst: u8,
        callee: u8,
        receiver: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let base = self.alloc_temps(2, span)?;
        self.emit_mov(base, callee, span);
        self.emit_mov(base + 1, receiver, span);
        self.emit_abc(Opcode::Call, base, 0, 0, span.point());
        self.emit_mov(dst, base, span);
        self.free_temps(mark);
        Ok(())
    }

    #[optimize(size)]
    pub(crate) fn emit_get_prop_atom(
        &mut self,
        dst: u8,
        object: u8,
        atom: Atom,
        span: Span,
    ) -> Result<(), JsError> {
        if let Some(slot) = self.ic_slot(atom) {
            self.emit_abc(Opcode::GetPropIc, dst, object, slot, span);
            return Ok(());
        }
        let mark = self.temp_mark();
        let key = self.alloc_temp(span)?;
        self.emit_atom_key_const(atom, key, span)?;
        self.emit_abc(Opcode::GetElem, dst, object, key, span);
        self.free_temps(mark);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::{DefaultHost, eval_fresh};

    fn run(source: &str) -> String {
        eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    fn run_settled(setup: &str, expr: &str) -> String {
        let mut realm = crate::Realm::new().expect("realm");
        let mut host = DefaultHost;
        realm
            .vm
            .eval_source(setup, &mut host)
            .unwrap_or_else(|e| panic!("{setup}: {e}"));
        crate::builtins::promise::drain_microtasks(&mut realm.vm, &mut host, 1024).expect("drain");
        let val = realm
            .vm
            .eval_source(expr, &mut host)
            .unwrap_or_else(|e| panic!("{expr}: {e}"));
        let text = crate::vm::ops::to_string_value_with_host(&mut realm.vm, &mut host, val);
        let text = text.expect("toString");
        let id = text.as_string().expect("string");
        String::from_utf16_lossy(&realm.vm.heap.string_code_units(id))
    }

    #[test]
    fn for_await_consumes_async_iterator() {
        let result = run_settled(
            r#"
            var result = "";
            var iterable = {};
            iterable[Symbol.asyncIterator] = function () {
              var i = 0;
              return { next: function () {
                i++;
                return Promise.resolve(i <= 2 ? { done: false, value: i * 10 } : { done: true });
              } };
            };
            async function f() {
              var out = [];
              for await (const x of iterable) out.push(x);
              result = out.join(",");
            }
            f();
            "#,
            "result",
        );
        assert_eq!(result, "10,20");
    }

    #[test]
    fn for_await_awaits_sync_iterator_values() {
        let result = run_settled(
            r#"
            var result = "";
            async function f() {
              var out = [];
              for await (const x of [Promise.resolve(1), 2]) out.push(x);
              result = out.join(",");
            }
            f();
            "#,
            "result",
        );
        assert_eq!(result, "1,2");
    }

    #[test]
    fn for_await_rejects_non_object_next_result() {
        let result = run_settled(
            r#"
            var result = "";
            var iterable = {};
            iterable[Symbol.asyncIterator] = function () {
              return { next: function () { return Promise.resolve(5); } };
            };
            async function f() {
              try {
                for await (const x of iterable) result = "looped";
              } catch (error) {
                result = error.name + ":" + (error.constructor === TypeError);
              }
            }
            f();
            "#,
            "result",
        );
        assert_eq!(result, "TypeError:true");
    }

    #[test]
    fn for_await_break_stops_iteration() {
        let result = run_settled(
            r#"
            var result = "";
            async function f() {
              var out = [];
              for await (const x of [Promise.resolve(1), 2, 3]) {
                if (x === 2) break;
                out.push(x);
              }
              result = out.join(",");
            }
            f();
            "#,
            "result",
        );
        assert_eq!(result, "1");
    }

    #[test]
    fn for_of_closes_iterator_on_break_and_throw() {
        let result = run(r#"
            var closes = 0;
            var iterable = {};
            iterable[Symbol.iterator] = function () {
              return {
                next: function () { return { done: false, value: 1 }; },
                return: function () { closes += 1; return {}; }
              };
            };
            for (var x of iterable) break;
            try {
              for (var y of iterable) throw new Error("x");
            } catch (error) {}
            String(closes);
            "#);
        assert_eq!(result, "2");
    }

    #[test]
    fn for_of_creates_fresh_lexical_binding_per_iteration() {
        let result = run(r#"
            let f = [];
            for (let x of [1, 2, 3]) f.push(() => x);
            f.map(fn => fn()).join(",");
            "#);
        assert_eq!(result, "1,2,3");
    }

    #[test]
    fn for_of_head_tdz_and_missing_iterator() {
        let result = run(r#"
            var out = [];
            try {
              let x = 1;
              for (let x of [x]) {}
            } catch (error) {
              out.push(error.name);
            }
            try {
              for (var y of {}) {}
            } catch (error) {
              out.push(error.name);
            }
            out.join(",");
            "#);
        assert_eq!(result, "ReferenceError,TypeError");
    }

    #[test]
    fn for_of_assignment_error_closes_iterator() {
        let result = run(r#"
            var closes = 0;
            var iterable = {};
            iterable[Symbol.iterator] = function () {
              return {
                next: function () { return { done: false, value: 1 }; },
                return: function () { closes += 1; return {}; }
              };
            };
            var x = { set attr(_) { throw new Error("set"); } };
            try {
              for (x.attr of iterable) {}
            } catch (error) {}
            String(closes);
            "#);
        assert_eq!(result, "1");
    }

    #[test]
    fn for_await_closes_async_iterator_on_break() {
        let result = run_settled(
            r#"
            var closes = 0;
            var iterator = {
              next: function () { return Promise.resolve({ done: false, value: 1 }); },
              return: function () { closes += 1; return Promise.resolve({}); }
            };
            var iterable = {};
            iterable[Symbol.asyncIterator] = function () { return iterator; };
            async function f() {
              for await (var x of iterable) break;
            }
            f();
            "#,
            "String(closes)",
        );
        assert_eq!(result, "1");
    }

    #[test]
    fn for_of_leaves_an_iterator_open_when_next_throws() {
        let result = run(r#"
            var closes = 0;
            var iterable = {};
            iterable[Symbol.iterator] = function () {
              return {
                next: function () { throw new Error("next"); },
                return: function () { closes += 1; return {}; }
              };
            };
            var message = "";
            try { for (var x of iterable) {} } catch (error) { message = error.message; }
            closes + ":" + message;
            "#);
        assert_eq!(result, "0:next");
    }

    #[test]
    fn for_await_async_iterator_value_is_not_awaited() {
        let sync_next = r#"
            var actual = [];
            var p = Promise.resolve(0);
            var iterable = { [Symbol.asyncIterator]() { return { next() { if (this.done) return {done: true}; this.done = true; return {done: false, value: p}; } }; } };
            async function f(){ actual.push('pre'); for await (var x of iterable) { actual.push('loop:' + (x === p)); } actual.push('post'); }
            Promise.resolve(0).then(function(){ actual.push('tick 1'); }).then(function(){ actual.push('tick 2'); });
            Object.defineProperty(Promise.prototype, 'constructor', { get: function(){ actual.push('ctor'); return Promise; }, configurable: true });
            f();
            "#;
        assert_eq!(
            run_settled(sync_next, "actual.join(',')"),
            "pre,tick 1,loop:true,tick 2,post"
        );
        let promise_next = r#"
            var actual = [];
            var p = Promise.resolve(0);
            var iterable = { [Symbol.asyncIterator]() { var done = false; return { next() { if (done) return Promise.resolve({done: true}); done = true; return Promise.resolve({done: false, value: p}); } }; } };
            async function f(){ actual.push('pre'); for await (var x of iterable) { actual.push('loop:' + (x === p)); } actual.push('post'); }
            Promise.resolve(0).then(function(){ actual.push('tick 1'); }).then(function(){ actual.push('tick 2'); });
            Object.defineProperty(Promise.prototype, 'constructor', { get: function(){ actual.push('ctor'); return Promise; }, configurable: true });
            f();
            "#;
        assert_eq!(
            run_settled(promise_next, "actual.join(',')"),
            "pre,ctor,tick 1,loop:true,ctor,tick 2,post"
        );
    }

    #[test]
    fn for_await_null_return_method_is_forwarded() {
        let result = run_settled(
            r#"
            var gets = 0;
            var iterator = {
              next: function () { return Promise.resolve({ done: false, value: 1 }); },
              get return() { gets += 1; return null; }
            };
            var iterable = {};
            iterable[Symbol.asyncIterator] = function () { return iterator; };
            async function f() {
              for await (var x of iterable) break;
            }
            f();
            "#,
            "String(gets)",
        );
        assert_eq!(result, "1");
    }
}
