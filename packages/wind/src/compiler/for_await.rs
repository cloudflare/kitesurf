// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lowering for sync `for of` and async `for await` iterator loops.

use crate::atom::Atom;
use crate::builtins::symbol::{SYMBOL_ASYNC_ITERATOR, SYMBOL_ITERATOR};
use crate::compiler::bytecode::*;
use crate::compiler::emit::{Compiler, PendingHandler};
use crate::compiler::scope::{pattern_names, BindingKind, NameList};
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::{ExprId, ExprKind, ForHead, PatId, PatKind, StmtId, VarKind};
use crate::value::Value;

use super::{
    BlockExit, Ctx, FinalizerFrame, R, STATE_JUMP_BASE, STATE_NORMAL, STATE_RETURN, STATE_THROW,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum IterKind {
    Sync,
    Await,
}

impl<'a> Compiler<'a> {
    pub(super) fn compile_for_of(
        &mut self,
        left: &ForHead,
        right: ExprId,
        body: StmtId,
        labels: &[Atom],
        span: Span,
        ctx: &mut Ctx,
    ) -> R {
        self.compile_for_head(IterKind::Sync, left, right, body, labels, span, ctx)
    }

    pub(super) fn compile_for_await(
        &mut self,
        left: &ForHead,
        right: ExprId,
        body: StmtId,
        labels: &[Atom],
        span: Span,
        ctx: &mut Ctx,
    ) -> R {
        self.compile_for_head(IterKind::Await, left, right, body, labels, span, ctx)
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_for_head(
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
        let saved_locals = self.ctx().locals_next;
        let saved_wide = self.ctx().wide_locals_next;
        let tdz_exit = self.enter_tdz_head_scope(left, span)?;
        let compiled = self.compile_expr_to(right, obj);
        if let Some(exit) = tdz_exit {
            self.leave_lexical_scope(exit, span);
        }
        self.restore_locals(saved_locals, saved_wide);
        compiled?;
        let (scope_exit, resets) = match self.enter_for_head_scope(left, span)? {
            Some((exit, resets)) => (Some(exit), resets),
            None => (None, smallvec::SmallVec::new()),
        };
        let per_iteration = scope_exit
            .as_ref()
            .map(|exit| (exit.scope_idx, exit.start_reg));
        let result = self.compile_for_iter_body(
            kind,
            left,
            (obj, self.arena.expr(right).span),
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

    /// Creates the TDZ environment used to evaluate the RHS of a lexical head.
    pub(super) fn enter_tdz_head_scope(
        &mut self,
        left: &ForHead,
        span: Span,
    ) -> Result<Option<BlockExit>, JsError> {
        let ForHead::Var(kind, decls) = left else {
            return Ok(None);
        };
        if !matches!(
            kind,
            VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing
        ) {
            return Ok(None);
        }
        let start = self.ctx().locals_next as u8;
        let scope_idx = self.push_scope_frame(start);
        let binding_kind = if *kind == VarKind::Let {
            BindingKind::Let
        } else {
            BindingKind::Const
        };
        let pats: Vec<PatId> = self
            .arena
            .declarators(*decls)
            .iter()
            .map(|decl| decl.pat)
            .collect();
        for pat in pats {
            let mut names = NameList::new();
            pattern_names(self.arena, pat, &mut names);
            for &(atom, _) in &names {
                let (reg, wide) = self.alloc_local_slot(span)?;
                self.bind_local_slot(atom, binding_kind, reg, wide, u32::MAX, true, false)?;
                self.emit_reset_local(reg, wide, span)?;
            }
        }
        Ok(Some(BlockExit {
            scope_idx,
            start_reg: start,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_for_iter_body(
        &mut self,
        kind: IterKind,
        left: &ForHead,
        (obj, obj_span): (u8, Span),
        body: StmtId,
        labels: &[Atom],
        span: Span,
        ctx: &mut Ctx,
        per_iteration: Option<(usize, u8)>,
        resets: &smallvec::SmallVec<[(u8, Option<u16>); 4]>,
    ) -> R {
        let mut using = self.prepare_for_head_using(ctx, left, span)?;
        let iter = self.alloc_hidden_locals(3, span)?;
        let (next, exhausted) = (iter + 1, iter + 2);
        let async_mode = match kind {
            IterKind::Sync => u8::MAX,
            IterKind::Await => self.alloc_hidden_local(span)?,
        };
        self.emit_bool(false, exhausted, span);
        match kind {
            IterKind::Sync => self.emit_sync_iterator_setup(iter, next, obj, obj_span)?,
            IterKind::Await => {
                self.emit_async_iterator_setup(iter, next, async_mode, obj, obj_span)?;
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
        self.ctx_mut().handlers_pending.push(PendingHandler {
            try_start,
            try_end,
            handler: trap_label,
            catch_reg: throw_reg,
            is_finally: false,
        });

        let pair_target = (kind == IterKind::Sync)
            .then(|| self.simple_pair_target(left))
            .flatten();
        let pair_ready = pair_target.map(|_| self.new_label());
        self.bind_label(loop_label);
        self.reset_prepared_using(using.as_ref(), span);
        let iter_mark = self.temp_mark();
        let val = self.alloc_temp(span)?;
        let stepped = self.new_label();
        if let (Some(pair_reg), Some(ready)) = (pair_target, pair_ready) {
            self.emit_iter_jump(ExtOp::IterStepPair, pair_reg, iter, ready, span);
            self.emit_jmp_if_true_label(exhausted, loop_exit, span);
        }
        if kind == IterKind::Sync {
            self.emit_iter_jump(ExtOp::IterStep, val, iter, stepped, span);
        }
        let result = self.alloc_temp(span)?;
        if kind == IterKind::Await {
            let sync_step = self.new_label();
            let result_ready = self.new_label();
            self.emit_jmp_if_false_label(async_mode, sync_step, span);
            self.emit_call_zero(result, next, iter, span)?;
            self.emit_await_op(result, result, span);
            self.emit_jmp_label(result_ready, span);
            self.bind_label(sync_step);
            self.emit_call_zero(result, next, iter, span)?;
            self.bind_label(result_ready);
        } else {
            self.emit_call_zero(result, next, iter, span)?;
        }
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
        if kind == IterKind::Await {
            let await_val = self.new_label();
            let val_ready = self.new_label();
            self.emit_jmp_if_false_label(async_mode, await_val, span);
            self.emit_jmp_label(val_ready, span);
            self.bind_label(await_val);
            self.emit_await_op(val, val, span);
            self.bind_label(val_ready);
        } else {
            self.bind_label(stepped);
            self.emit_jmp_if_true_label(exhausted, loop_exit, span);
        }
        // An error from the iterator itself must not call its return method.
        self.bind_label(try_start);

        for &(reg, wide) in resets {
            self.emit_reset_local(reg, wide, span)?;
        }
        let assigned = self.assign_for_of_head(left, val, span, ctx);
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
        let body_result = self.compile_for_body_with_using(ctx, body, using.take(), span);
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
        match kind {
            IterKind::Sync => self.emit_sync_close(iter, state_reg, value_reg, span)?,
            IterKind::Await => self.emit_async_close(iter, state_reg, value_reg, span)?,
        }
        self.bind_label(skip_close);
        if let Some((scope_idx, start_reg)) = per_iteration {
            self.emit_scope_close_if_captured(scope_idx, start_reg, span);
        }
        self.emit_finalizer_dispatch(ctx, &frame, span)?;
        self.bind_label(loop_exit);
        Ok(())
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

    fn assign_for_of_head(
        &mut self,
        left: &ForHead,
        val: u8,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        match left {
            ForHead::Var(kind, decls) => {
                if let Some(decl) = self.arena.declarators(*decls).first() {
                    if kind.is_using() {
                        self.emit_using_head_binding(ctx, decl.pat, val, span)?;
                    } else {
                        let span = self.arena.pat(decl.pat).span;
                        self.bind_pattern_from_reg(decl.pat, val, span)?;
                    }
                }
                Ok(())
            }
            ForHead::Expr(expr) => {
                let mut target = *expr;
                while let ExprKind::Paren { inner } = self.arena.expr(target).kind {
                    target = inner;
                }
                self.assign_destructure_expr(target, val, span)
            }
        }
    }

    fn emit_sync_iterator_setup(
        &mut self,
        iter: u8,
        next: u8,
        obj: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let ready = self.new_label();
        self.emit_iter_jump(ExtOp::IterOpen, obj, iter, ready, span);
        let mark = self.temp_mark();
        let method = self.alloc_temp(span)?;
        self.emit_iterator_method(method, obj, SYMBOL_ITERATOR, span)?;
        self.emit_create_iterator(iter, method, obj, span)?;
        self.emit_check_object(iter, CHECK_ITERATOR, span);
        self.emit_get_prop_atom(next, iter, Atom::NEXT, span)?;
        self.free_temps(mark);
        self.bind_label(ready);
        Ok(())
    }

    fn emit_async_iterator_setup(
        &mut self,
        iter: u8,
        next: u8,
        async_mode: u8,
        obj: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let method = self.alloc_temp(span)?;
        self.emit_iterator_method(method, obj, SYMBOL_ASYNC_ITERATOR, span)?;
        let sync_init = self.new_label();
        let ready = self.new_label();
        self.emit_ext_nullish_jump(ExtOp::JmpIfNullish, method, sync_init, span);
        self.emit_call_zero(iter, method, obj, span)?;
        self.emit_check_object(iter, CHECK_ASYNC_ITERATOR, span);
        let next_atom = self.atoms.intern("next");
        self.emit_get_prop_atom(next, iter, next_atom, span)?;
        self.emit_bool(true, async_mode, span);
        self.emit_jmp_label(ready, span);
        self.bind_label(sync_init);
        self.emit_iterator_method(method, obj, SYMBOL_ITERATOR, span)?;
        let present = self.new_label();
        self.emit_ext_nullish_jump(ExtOp::JmpIfNotNullish, method, present, span);
        self.emit_throw_known(KnownError::NotAsyncIterable, obj, span);
        self.bind_label(present);
        self.emit_call_zero(iter, method, obj, span)?;
        self.emit_check_object(iter, CHECK_ITERATOR, span);
        self.emit_get_prop_atom(next, iter, next_atom, span)?;
        self.emit_call_hidden_two(method, "\0ks_async_from_sync_create", iter, next, span)?;
        self.emit_mov(iter, method, span);
        self.emit_get_prop_atom(next, iter, next_atom, span)?;
        self.emit_bool(true, async_mode, span);
        self.bind_label(ready);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_call_hidden_two(
        &mut self,
        dst: u8,
        name: &str,
        left: u8,
        right: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let base = self.alloc_temps(4, span)?;
        self.emit_load_named_global(base, name, span)?;
        self.emit_undefined(base + 1, span);
        self.emit_mov(base + 2, left, span);
        self.emit_mov(base + 3, right, span);
        self.emit_abc(Opcode::Call, base, 2, 0, span.point());
        self.emit_mov(dst, base, span);
        self.free_temps(mark);
        Ok(())
    }

    pub(in crate::compiler) fn emit_iterator_method(
        &mut self,
        method: u8,
        obj: u8,
        symbol: crate::value::SymbolId,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let key = self.alloc_temp(span)?;
        self.emit_const_value(key, Value::from_symbol(symbol), span)?;
        self.emit_abc(Opcode::GetElem, method, obj, key, span);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_sync_close(
        &mut self,
        iter: u8,
        state_reg: u8,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        self.emit_iterator_close(false, iter, state_reg, value_reg, span)
    }

    fn emit_async_close(
        &mut self,
        iter: u8,
        state_reg: u8,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        self.emit_iterator_close(true, iter, state_reg, value_reg, span)
    }

    /// Closes the iterator, forwarding errors only for non-throw completions.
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
        self.ctx_mut().handlers_pending.push(PendingHandler {
            try_start,
            try_end,
            handler: trap,
            catch_reg: err_reg,
            is_finally: false,
        });
        self.bind_label(try_start);
        let ret = self.alloc_temp(span)?;
        let return_atom = self.atoms.intern("return");
        self.emit_get_prop_atom(ret, iter, return_atom, span)?;
        let skip_call = self.new_label();
        self.emit_ext_nullish_jump(ExtOp::JmpIfNullish, ret, skip_call, span);
        let result = self.alloc_temp(span)?;
        self.emit_call_zero(result, ret, iter, span)?;
        if is_async {
            self.emit_await_op(result, result, span);
        }
        self.emit_check_object(result, CHECK_STEP_RESULT, span);
        self.bind_label(skip_call);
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

    fn emit_finalizer_dispatch(
        &mut self,
        ctx: &mut Ctx,
        frame: &FinalizerFrame,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let base = self.alloc_temps(2, span)?;
        let (state_reg, cmp) = (frame.state_reg, base + 1);
        self.emit_number(base, f64::from(STATE_RETURN), span)?;
        self.emit_abc(Opcode::StrictEq, cmp, state_reg, base, span);
        let skip = self.new_label();
        self.emit_jmp_if_false_label(cmp, skip, span);
        self.emit_finalizer_return(ctx, frame.value_reg, span)?;
        self.bind_label(skip);
        self.emit_number(base, f64::from(STATE_THROW), span)?;
        self.emit_abc(Opcode::StrictEq, cmp, state_reg, base, span);
        let skip = self.new_label();
        self.emit_jmp_if_false_label(cmp, skip, span);
        self.emit_ext(ExtOp::Throw, frame.value_reg as u16, 0, span);
        self.bind_label(skip);
        for &slot in &frame.jumps {
            self.emit_number(base, f64::from(STATE_JUMP_BASE + slot as i32), span)?;
            self.emit_abc(Opcode::StrictEq, cmp, state_reg, base, span);
            let skip = self.new_label();
            self.emit_jmp_if_false_label(cmp, skip, span);
            self.emit_finalizer_jump(ctx, slot / 2, slot % 2 == 1, span)?;
            self.bind_label(skip);
        }
        self.free_temps(mark);
        Ok(())
    }

    /// Calls the method that creates an iterator. A failure says that `source` is not iterable.
    pub(in crate::compiler) fn emit_create_iterator(
        &mut self,
        dst: u8,
        method: u8,
        source: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let base = self.alloc_temps(2, span)?;
        self.emit_mov(base, method, span);
        self.emit_mov(base + 1, source, span);
        self.emit_abc(Opcode::Call, base, 0, CALL_ITERATOR_METHOD, span);
        self.emit_mov(dst, base, span);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_call_zero(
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
