// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `try`/`catch`/`finally` lowering.

use super::{Ctx, R, STATE_JUMP_BASE, STATE_NORMAL, STATE_RETURN, STATE_THROW};
use crate::compiler::bytecode::*;
use crate::compiler::emit::PendingHandler;
use crate::compiler::scope::{BindingKind, LexDecls, analyze_params, declare_param_names};
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::{CatchClause, PatKind, StmtId};

impl<'a> crate::compiler::emit::Compiler<'a> {
    pub(super) fn compile_try(
        &mut self,
        block: StmtId,
        handler: Option<&CatchClause>,
        finalizer: StmtId,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        self.ctx_mut().locals.open_handlers += 1;
        let result = self.compile_try_parts(block, handler, finalizer, span, ctx);
        self.ctx_mut().locals.open_handlers -= 1;
        result
    }

    fn compile_try_parts(
        &mut self,
        block: StmtId,
        handler: Option<&CatchClause>,
        finalizer: StmtId,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let try_locals = self.ctx().locals_next;
        let try_wide = self.ctx().wide_locals_next;
        let capture_base = self.ctx().capture_events;
        if finalizer.is_none() {
            let Some(clause) = handler else {
                return self.compile_stmt_with(block, ctx);
            };
            let try_start = self.new_label();
            let try_end = self.new_label();
            let handler_label = self.new_label();
            let after = self.new_label();
            let catch_reg = self.alloc_hidden_local(span)?;
            self.bind_label(try_start);
            self.compile_stmt_with(block, ctx)?;
            self.bind_label(try_end);
            self.ctx_mut().handlers_pending.push(PendingHandler {
                try_start,
                try_end,
                handler: handler_label,
                catch_reg,
                is_finally: false,
            });
            self.emit_jmp_label(after, span);
            self.bind_label(handler_label);
            if self.ctx().capture_events != capture_base {
                self.close_upvalues_from(try_locals, try_wide, span);
            }
            self.compile_catch_clause(clause, catch_reg, span, ctx)?;
            self.bind_label(after);
            return Ok(());
        }
        let try_start = self.new_label();
        let try_end = self.new_label();
        let catch_end = self.new_label();
        let trap_label = self.new_label();
        let finally_label = self.new_label();
        let catch_label = handler.map(|_| self.new_label());
        let state_reg = self.alloc_hidden_local(span)?;
        let value_reg = self.alloc_hidden_local(span)?;
        let throw_reg = self.alloc_hidden_local(span)?;
        let catch_reg = match catch_label {
            Some(_) => self.alloc_hidden_local(span)?,
            None => throw_reg,
        };
        self.push_finalizer(ctx, state_reg, value_reg, finally_label);
        self.ctx_mut().handlers_pending.push(PendingHandler {
            try_start,
            try_end,
            handler: catch_label.unwrap_or(trap_label),
            catch_reg,
            is_finally: false,
        });
        self.bind_label(try_start);
        self.compile_stmt_with(block, ctx)?;
        self.bind_label(try_end);
        self.emit_number(state_reg, f64::from(STATE_NORMAL), span)?;
        self.emit_jmp_label(finally_label, span);
        if let Some(clause) = handler {
            let catch_label = catch_label.expect("catch label");
            self.bind_label(catch_label);
            self.ctx_mut().handlers_pending.push(PendingHandler {
                try_start: catch_label,
                try_end: catch_end,
                handler: trap_label,
                catch_reg: throw_reg,
                is_finally: false,
            });
            if self.ctx().capture_events != capture_base {
                self.close_upvalues_from(try_locals, try_wide, span);
            }
            self.compile_catch_clause(clause, catch_reg, span, ctx)?;
            self.bind_label(catch_end);
            self.emit_number(state_reg, f64::from(STATE_NORMAL), span)?;
            self.emit_jmp_label(finally_label, span);
        }
        self.bind_label(trap_label);
        self.emit_mov(value_reg, throw_reg, span);
        self.emit_number(state_reg, f64::from(STATE_THROW), span)?;
        self.emit_jmp_label(finally_label, span);
        let frame = self.pop_finalizer(ctx).expect("finalizer frame");
        self.bind_label(finally_label);
        if self.ctx().capture_events != capture_base {
            self.close_upvalues_from(try_locals, try_wide, span);
        }
        let saved = self.enter_finally_completion(ctx, span)?;
        self.compile_stmt_with(finalizer, ctx)?;
        self.leave_finally_completion(ctx, saved, span);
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

    pub(super) fn compile_catch_clause(
        &mut self,
        cl: &CatchClause,
        reg: u8,
        span: Span,
        ctx: &mut Ctx,
    ) -> R {
        let saved_locals = self.ctx().locals_next;
        let saved_wide = self.ctx().wide_locals_next;
        let pat = cl.param;
        let simple = !pat.is_none() && matches!(self.arena.pat(pat).kind, PatKind::Ident(_));
        let scope_start = if simple { reg } else { saved_locals as u8 };
        let scope_idx = self.push_scope_frame(scope_start);
        self.set_current_catch_simple(simple);
        if !pat.is_none() {
            let node = self.arena.pat(pat);
            if let PatKind::Ident(atom) = node.kind {
                self.bind_local(atom, BindingKind::Catch, reg, 0, false, false)?;
            } else {
                let mut decls = LexDecls::new();
                declare_param_names(self.arena, pat, BindingKind::Catch, &mut decls);
                let param = core::iter::once(pat);
                analyze_params(self.arena, param, &mut decls, self.atom_eval);
                for decl in decls {
                    let (local, wide) = self.alloc_local_slot(span)?;
                    let (at, early) = (decl.init_pos, decl.needs_tdz);
                    self.bind_local_slot(decl.atom, decl.kind, local, wide, at, early, false)?;
                    if early {
                        self.emit_reset_local(local, wide, span)?;
                    }
                }
                self.bind_pattern_from_reg(pat, reg, node.span)?;
            }
        }
        self.clear_completion(ctx, span);
        let result = self.compile_stmt_with(cl.body, ctx);
        self.emit_scope_close_if_captured(scope_idx, scope_start, span);
        self.pop_scope_frame();
        self.restore_locals(saved_locals, saved_wide);
        result
    }
}
