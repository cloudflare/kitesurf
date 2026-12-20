// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lowering for sync `for of` and async `for await` iterator loops.

use crate::atom::Atom;
use crate::builtins::symbol::SYMBOL_ASYNC_ITERATOR;
use crate::compiler::bytecode::{ExtOp, Opcode};
use crate::compiler::emit::{Compiler, FixupKind};
use crate::error::Span;
use crate::parser::ast::{ExprId, ForHead, StmtId};
use crate::parser::PError as JsError;
use crate::value::Value;

use super::{Ctx, R};

impl<'a> Compiler<'a> {
    pub(super) fn compile_for_of(
        &mut self,
        left: &ForHead,
        right: ExprId,
        body: StmtId,
        label: Option<Atom>,
        span: Span,
        ctx: &mut Ctx,
    ) -> R {
        let scope_exit = self.enter_for_head_scope(left, span)?;
        let result = self.compile_for_of_body(left, right, body, label, span, ctx);
        if let Some(exit) = scope_exit {
            self.leave_lexical_scope(exit, span);
        }
        result
    }

    fn compile_for_of_body(
        &mut self,
        left: &ForHead,
        right: ExprId,
        body: StmtId,
        label: Option<Atom>,
        span: Span,
        ctx: &mut Ctx,
    ) -> R {
        let mut using = self.prepare_for_head_using(ctx, left, span)?;
        let mark = self.temp_mark();
        let obj = self.alloc_temp(span)?;
        self.compile_expr_to(right, obj)?;
        let iter = self.alloc_hidden_local(span)?;
        self.emit_ext(ExtOp::GetIter, iter as u16, obj as u32, span);
        let loop_label = self.new_label();
        let done = self.new_label();
        self.bind_label(loop_label);
        self.reset_prepared_using(using.as_ref(), span);
        let iter_mark = self.temp_mark();
        let val = self.alloc_temp(span)?;
        let pc = self.ctx().code.len();
        self.emit_ext(
            ExtOp::IterNext,
            (val as u16) | ((iter as u16) << 8),
            0,
            span,
        );
        self.add_fixup(pc, done, FixupKind::ExtRel24);
        let assigned = self.assign_for_head(left, val, span, ctx);
        if assigned.is_ok() {
            self.ctx_mut().break_stack.push((label, done, loop_label));
            let body_result = self.compile_for_body_with_using(ctx, body, using.take(), span);
            self.ctx_mut().break_stack.pop();
            if let Err(err) = body_result {
                self.free_temps(iter_mark);
                self.free_temps(mark);
                return Err(err);
            }
        }
        self.free_temps(iter_mark);
        assigned?;
        self.emit_jmp_label(loop_label, span);
        self.bind_label(done);
        self.emit_ext(ExtOp::IterClose, iter as u16, 0, span);
        self.free_temps(mark);
        Ok(())
    }

    pub(super) fn compile_for_await(
        &mut self,
        left: &ForHead,
        right: ExprId,
        body: StmtId,
        label: Option<Atom>,
        span: Span,
        ctx: &mut Ctx,
    ) -> R {
        let scope_exit = self.enter_for_head_scope(left, span)?;
        let result = self.compile_for_await_body(left, right, body, label, span, ctx);
        if let Some(exit) = scope_exit {
            self.leave_lexical_scope(exit, span);
        }
        result
    }

    fn compile_for_await_body(
        &mut self,
        left: &ForHead,
        right: ExprId,
        body: StmtId,
        label: Option<Atom>,
        span: Span,
        ctx: &mut Ctx,
    ) -> R {
        let mut using = self.prepare_for_head_using(ctx, left, span)?;
        let mark = self.temp_mark();
        let iter = self.alloc_hidden_local(span)?;
        let next_method = self.alloc_hidden_local(span)?;
        let async_mode = self.alloc_hidden_local(span)?;
        let obj = self.alloc_temp(span)?;
        self.compile_expr_to(right, obj)?;
        self.emit_for_await_iterator(iter, next_method, async_mode, obj, span)?;
        let loop_label = self.new_label();
        let done = self.new_label();
        self.bind_label(loop_label);
        self.reset_prepared_using(using.as_ref(), span);
        let iter_mark = self.temp_mark();
        let val = self.alloc_temp(span)?;
        self.emit_for_await_step(val, iter, next_method, async_mode, done, span)?;
        let assigned = self.assign_for_head(left, val, span, ctx);
        if assigned.is_ok() {
            self.ctx_mut().break_stack.push((label, done, loop_label));
            let body_result = self.compile_for_body_with_using(ctx, body, using.take(), span);
            self.ctx_mut().break_stack.pop();
            if let Err(err) = body_result {
                self.free_temps(iter_mark);
                self.free_temps(mark);
                return Err(err);
            }
        }
        self.free_temps(iter_mark);
        assigned?;
        self.emit_jmp_label(loop_label, span);
        self.bind_label(done);
        self.emit_ext(ExtOp::IterClose, iter as u16, 0, span);
        self.free_temps(mark);
        Ok(())
    }

    /// Resolves the async iterator, or a sync token when Symbol.asyncIterator is absent.
    fn emit_for_await_iterator(
        &mut self,
        iter: u8,
        next_method: u8,
        async_mode: u8,
        obj: u8,
        span: Span,
    ) -> R {
        let method = self.alloc_temp(span)?;
        let key = self.alloc_temp(span)?;
        self.emit_const_value(key, Value::from_symbol(SYMBOL_ASYNC_ITERATOR), span)?;
        self.emit_abc(Opcode::GetElem, method, obj, key, span);
        let sync_init = self.new_label();
        let iter_ready = self.new_label();
        self.emit_ext_nullish_jump(ExtOp::JmpIfNullish, method, sync_init, span);
        self.emit_call_zero(iter, method, obj, span)?;
        self.emit_require_typeof_any(iter, &["object", "function"], span)?;
        let next_atom = self.atoms.intern("next");
        self.emit_get_prop_atom(next_method, iter, next_atom, span)?;
        self.emit_require_typeof_any(next_method, &["function"], span)?;
        self.emit_bool(true, async_mode, span);
        self.emit_jmp_label(iter_ready, span);
        self.bind_label(sync_init);
        self.emit_ext(ExtOp::GetIter, iter as u16, obj as u32, span);
        self.emit_bool(false, async_mode, span);
        self.bind_label(iter_ready);
        Ok(())
    }

    /// Awaits the next iterator result, checks `done`, and awaits the yielded value.
    fn emit_for_await_step(
        &mut self,
        val: u8,
        iter: u8,
        next_method: u8,
        async_mode: u8,
        done: usize,
        span: Span,
    ) -> R {
        let sync_step = self.new_label();
        let value_ready = self.new_label();
        self.emit_jmp_if_false_label(async_mode, sync_step, span);
        let result = self.alloc_temp(span)?;
        self.emit_call_zero(result, next_method, iter, span)?;
        self.emit_ext(ExtOp::Await, result as u16, result as u32, span);
        self.emit_require_typeof_any(result, &["object", "function"], span)?;
        let done_reg = self.alloc_temp(span)?;
        let done_atom = self.atoms.intern("done");
        self.emit_get_prop_atom(done_reg, result, done_atom, span)?;
        self.emit_jmp_if_true_label(done_reg, done, span);
        let value_atom = self.atoms.intern("value");
        self.emit_get_prop_atom(val, result, value_atom, span)?;
        self.emit_jmp_label(value_ready, span);
        self.bind_label(sync_step);
        let pc = self.ctx().code.len();
        self.emit_ext(
            ExtOp::IterNext,
            (val as u16) | ((iter as u16) << 8),
            0,
            span,
        );
        self.add_fixup(pc, done, FixupKind::ExtRel24);
        self.bind_label(value_ready);
        self.emit_ext(ExtOp::Await, val as u16, val as u32, span);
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
        self.emit_abc(Opcode::Call, base, 0, 0, span);
        self.emit_mov(dst, base, span);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_get_prop_atom(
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

    fn emit_require_typeof_any(
        &mut self,
        reg: u8,
        names: &[&str],
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let kind = self.alloc_temp(span)?;
        let key = self.alloc_temp(span)?;
        let cmp = self.alloc_temp(span)?;
        self.emit_ext(ExtOp::TypeOf, kind as u16, reg as u32, span);
        let ok = self.new_label();
        for name in names {
            let atom = self.atoms.intern(name);
            self.emit_atom_key_const(atom, key, span)?;
            self.emit_abc(Opcode::StrictEq, cmp, kind, key, span);
            self.emit_jmp_if_true_label(cmp, ok, span);
        }
        self.emit_throw_type_error(span)?;
        self.bind_label(ok);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_throw_type_error(&mut self, span: Span) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let base = self.alloc_temps(2, span)?;
        let atom = self.atoms.intern("TypeError");
        let idx = self.chunk_atom_idx(atom)?;
        self.emit_abx(Opcode::GetGlobalIc, base, idx, span);
        self.emit_undefined(base + 1, span);
        self.emit_abc(Opcode::Call, base, 0, 0, span);
        self.emit_ext(ExtOp::Throw, base as u16, 0, span);
        self.free_temps(mark);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::eval_fresh;

    fn run(source: &str) -> String {
        eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn for_await_consumes_async_iterator() {
        let result = run(r#"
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
            result;
            "#);
        assert_eq!(result, "10,20");
    }

    #[test]
    fn for_await_awaits_sync_iterator_values() {
        let result = run(r#"
            var result = "";
            async function f() {
              var out = [];
              for await (const x of [Promise.resolve(1), 2]) out.push(x);
              result = out.join(",");
            }
            f();
            result;
            "#);
        assert_eq!(result, "1,2");
    }

    #[test]
    fn for_await_rejects_non_object_next_result() {
        let result = run(r#"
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
            result;
            "#);
        assert_eq!(result, "TypeError:true");
    }

    #[test]
    fn for_await_break_stops_iteration() {
        let result = run(r#"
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
            result;
            "#);
        assert_eq!(result, "1");
    }
}
