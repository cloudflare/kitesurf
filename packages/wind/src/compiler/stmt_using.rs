// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Explicit Resource Management lowering: `using` and `await using`.

use crate::atom::Atom;
use crate::builtins::symbol::{SYMBOL_ASYNC_DISPOSE, SYMBOL_DISPOSE};
use crate::compiler::bytecode::*;
use crate::compiler::emit::{Compiler, PendingHandler};
use crate::compiler::module::ModItem;
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::*;
use crate::value::{SymbolId, Value};

use super::{Ctx, FinalizerFrame, R, STATE_JUMP_BASE, STATE_NORMAL, STATE_RETURN, STATE_THROW};

/// One statically collected `using` declarator.
#[derive(Clone, Copy)]
pub(super) struct UsingEntry {
    pub pat: PatId,
    pub is_async: bool,
}

/// Hidden registers backing one disposable resource.
#[derive(Clone, Copy)]
pub(super) struct UsingResource {
    pub pat: PatId,
    pub value_reg: u8,
    pub method_reg: u8,
    pub active_reg: u8,
    pub async_hint_reg: u8,
    pub is_async: bool,
}

/// Resources allocated for a scope before its body is compiled.
pub(super) struct UsingPrepared {
    pub resources: Vec<UsingResource>,
}

/// State for a using scope whose protected region is being compiled.
pub(super) struct UsingEnter {
    state_reg: u8,
    value_reg: u8,
    throw_reg: u8,
    error_reg: u8,
    try_end: usize,
    trap_label: usize,
    finally_label: usize,
    saved_locals: u16,
    saved_wide: u16,
    capture_base: u32,
}

/// A compile-time using scope frame tracked alongside finalizers.
pub(super) struct UsingScope {
    pub resources: Vec<UsingResource>,
}

pub(super) fn collect_using_stmt_entries(arena: &AstArena, stmts: &[StmtId]) -> Vec<UsingEntry> {
    let mut out = Vec::new();
    for &stmt in stmts {
        if let StmtKind::VarDecl { kind, decls } = &arena.stmt(stmt).kind
            && kind.is_using()
        {
            for decl in arena.declarators(*decls) {
                out.push(UsingEntry {
                    pat: decl.pat,
                    is_async: kind.is_await_using(),
                });
            }
        }
    }
    out
}

pub(super) fn collect_using_range_entries(
    arena: &AstArena,
    kind: VarKind,
    decls: Range,
) -> Vec<UsingEntry> {
    if !kind.is_using() {
        return Vec::new();
    }
    arena
        .declarators(decls)
        .iter()
        .map(|decl| UsingEntry {
            pat: decl.pat,
            is_async: kind.is_await_using(),
        })
        .collect()
}

impl<'a> Compiler<'a> {
    pub(crate) fn compile_module_items_with_using(
        &mut self,
        items: &[ModItem],
        default_atom: Atom,
    ) -> Result<(), JsError> {
        let stmts: Vec<StmtId> = items
            .iter()
            .filter_map(|item| match item {
                ModItem::Stmt(stmt) => Some(*stmt),
                _ => None,
            })
            .collect();
        let entries = collect_using_stmt_entries(self.arena, &stmts);
        let span = stmts
            .first()
            .map(|&stmt| self.arena.stmt(stmt).span)
            .unwrap_or_default();
        let mut ctx = Ctx::default();
        let enter = if entries.is_empty() {
            None
        } else {
            Some(self.enter_using_scope(&mut ctx, &entries, span)?)
        };
        let result = self.compile_module_items_with_ctx(items, default_atom, span, &mut ctx);
        if result.is_ok()
            && let Some(enter) = enter
        {
            self.finish_using_scope(&mut ctx, enter, span)?;
        }
        result
    }

    fn compile_module_items_with_ctx(
        &mut self,
        items: &[ModItem],
        default_atom: Atom,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        for item in items {
            match item {
                ModItem::Stmt(stmt) => {
                    if !self.emit_module_var_decl(*stmt, span)? {
                        self.compile_stmt_with(*stmt, ctx)?;
                    }
                }
                ModItem::DefaultExpr(expr) => {
                    self.emit_module_default_expr(*expr, default_atom, span)?;
                }
                ModItem::DefaultClass(class, name) => {
                    let target = name.unwrap_or(default_atom);
                    self.emit_module_class(*class, target, span)?;
                }
                ModItem::DefaultFunction | ModItem::Skip => {}
            }
        }
        Ok(())
    }

    pub(super) fn prepare_using_scope(
        &mut self,
        ctx: &mut Ctx,
        entries: &[UsingEntry],
        span: Span,
    ) -> Result<UsingPrepared, JsError> {
        let mut resources = Vec::with_capacity(entries.len());
        for entry in entries {
            let value_reg = self.alloc_hidden_local(span)?;
            let method_reg = self.alloc_hidden_local(span)?;
            let active_reg = self.alloc_hidden_local(span)?;
            let async_hint_reg = self.alloc_hidden_local(span)?;
            resources.push(UsingResource {
                pat: entry.pat,
                value_reg,
                method_reg,
                active_reg,
                async_hint_reg,
                is_async: entry.is_async,
            });
        }
        ctx.using_scopes.push(UsingScope {
            resources: resources.clone(),
        });
        Ok(UsingPrepared { resources })
    }

    pub(super) fn reset_prepared_using(&mut self, prepared: Option<&UsingPrepared>, span: Span) {
        let Some(prepared) = prepared else {
            return;
        };
        for resource in &prepared.resources {
            self.emit_bool(false, resource.active_reg, span);
        }
    }

    pub(super) fn enter_using_scope(
        &mut self,
        ctx: &mut Ctx,
        entries: &[UsingEntry],
        span: Span,
    ) -> Result<UsingEnter, JsError> {
        let prepared = self.prepare_using_scope(ctx, entries, span)?;
        self.reset_prepared_using(Some(&prepared), span);
        self.enter_prepared_using_scope(ctx, prepared, span)
    }

    pub(super) fn enter_prepared_using_scope(
        &mut self,
        ctx: &mut Ctx,
        prepared: UsingPrepared,
        span: Span,
    ) -> Result<UsingEnter, JsError> {
        let _ = prepared;
        let saved_locals = self.ctx().locals_next;
        let saved_wide = self.ctx().wide_locals_next;
        let capture_base = self.ctx().capture_events;
        let state_reg = self.alloc_hidden_local(span)?;
        let value_reg = self.alloc_hidden_local(span)?;
        let throw_reg = self.alloc_hidden_local(span)?;
        let error_reg = self.alloc_hidden_local(span)?;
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
        self.bind_label(try_start);
        Ok(UsingEnter {
            state_reg,
            value_reg,
            throw_reg,
            error_reg,
            try_end,
            trap_label,
            finally_label,
            saved_locals,
            saved_wide,
            capture_base,
        })
    }

    pub(super) fn finish_using_scope(&mut self, ctx: &mut Ctx, enter: UsingEnter, span: Span) -> R {
        let frame = self.pop_finalizer(ctx).ok_or_else(|| {
            JsError::new(
                crate::error::ErrorKind::InternalError,
                "missing using finalizer frame",
            )
        })?;
        let scope = ctx.using_scopes.pop().ok_or_else(|| {
            JsError::new(
                crate::error::ErrorKind::InternalError,
                "missing using scope frame",
            )
        })?;
        self.bind_label(enter.try_end);
        self.emit_jmp_label(enter.finally_label, span);
        self.bind_label(enter.trap_label);
        self.emit_mov(enter.value_reg, enter.throw_reg, span);
        self.emit_number(enter.state_reg, f64::from(STATE_THROW), span)?;
        self.emit_jmp_label(enter.finally_label, span);
        self.bind_label(enter.finally_label);
        if self.ctx().capture_events != enter.capture_base {
            self.close_upvalues_from(enter.saved_locals, enter.saved_wide, span);
        }
        self.emit_using_cleanup(
            &scope.resources,
            enter.state_reg,
            enter.value_reg,
            enter.error_reg,
            span,
        )?;
        self.emit_using_dispatch(ctx, &frame, enter.state_reg, enter.value_reg, span)?;
        // The chunk loader requires a terminal Return or Throw; Nop ignores its payload.
        self.emit_ext(ExtOp::Nop, 0, u32::from(Opcode::Return as u8), span);
        Ok(())
    }

    pub(super) fn using_entries_for_head(&self, left: &ForHead) -> Vec<UsingEntry> {
        let ForHead::Var(kind, decls) = left else {
            return Vec::new();
        };
        collect_using_range_entries(self.arena, *kind, *decls)
    }

    pub(super) fn prepare_for_head_using(
        &mut self,
        ctx: &mut Ctx,
        left: &ForHead,
        span: Span,
    ) -> Result<Option<UsingPrepared>, JsError> {
        let entries = self.using_entries_for_head(left);
        if entries.is_empty() {
            return Ok(None);
        }
        Ok(Some(self.prepare_using_scope(ctx, &entries, span)?))
    }

    pub(super) fn compile_for_body_with_using(
        &mut self,
        ctx: &mut Ctx,
        body: StmtId,
        prepared: Option<UsingPrepared>,
        span: Span,
    ) -> R {
        let Some(prepared) = prepared else {
            return self.compile_stmt_with(body, ctx);
        };
        let enter = self.enter_prepared_using_scope(ctx, prepared, span)?;
        let result = self.compile_stmt_with(body, ctx);
        if result.is_ok() {
            self.finish_using_scope(ctx, enter, span)?;
        }
        result
    }

    fn resource_for_pat(&self, ctx: &Ctx, pat: PatId) -> Option<UsingResource> {
        ctx.using_scopes
            .last()?
            .resources
            .iter()
            .find(|resource| resource.pat == pat)
            .copied()
    }

    pub(super) fn emit_using_declaration(
        &mut self,
        ctx: &mut Ctx,
        pat: PatId,
        init: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let Some(resource) = self.resource_for_pat(ctx, pat) else {
            return self.emit_decl_init(pat, init, VarKind::Const, span);
        };
        let mark = self.temp_mark();
        let value_tmp = self.alloc_temp(span)?;
        self.compile_expr_to(init, value_tmp)?;
        if self.is_anonymous_function_definition(init)
            && let PatKind::Ident(atom) = self.arena.pat(pat).kind
        {
            self.emit_using_name(value_tmp, atom, span)?;
        }
        self.emit_using_record(resource, value_tmp, span)?;
        self.bind_pattern_from_reg(pat, value_tmp, span)?;
        self.free_temps(mark);
        Ok(())
    }

    pub(super) fn emit_using_head_binding(
        &mut self,
        ctx: &mut Ctx,
        pat: PatId,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let Some(resource) = self.resource_for_pat(ctx, pat) else {
            return self.bind_pattern_from_reg(pat, value_reg, span);
        };
        self.emit_using_record(resource, value_reg, span)?;
        self.bind_pattern_from_reg(pat, value_reg, span)
    }

    fn emit_using_record(
        &mut self,
        resource: UsingResource,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        if resource.is_async {
            let nullish_label = self.new_label();
            let async_label = self.new_label();
            let check_label = self.new_label();
            let missing_label = self.new_label();
            let done_label = self.new_label();
            self.emit_ext_nullish_jump(ExtOp::JmpIfNullish, value_reg, nullish_label, span);
            self.emit_require_using_object(value_reg, span)?;
            self.emit_get_symbol_prop(resource.method_reg, value_reg, SYMBOL_ASYNC_DISPOSE, span)?;
            self.emit_ext_nullish_jump(
                ExtOp::JmpIfNotNullish,
                resource.method_reg,
                async_label,
                span,
            );
            self.emit_get_symbol_prop(resource.method_reg, value_reg, SYMBOL_DISPOSE, span)?;
            self.emit_ext_nullish_jump(
                ExtOp::JmpIfNullish,
                resource.method_reg,
                missing_label,
                span,
            );
            self.emit_bool(false, resource.async_hint_reg, span);
            self.emit_jmp_label(check_label, span);
            self.bind_label(async_label);
            self.emit_bool(true, resource.async_hint_reg, span);
            self.bind_label(check_label);
            self.emit_require_callable(resource.method_reg, span)?;
            self.emit_mov(resource.value_reg, value_reg, span);
            self.emit_bool(true, resource.active_reg, span);
            self.emit_jmp_label(done_label, span);
            self.bind_label(nullish_label);
            self.emit_undefined(resource.method_reg, span);
            self.emit_bool(true, resource.async_hint_reg, span);
            self.emit_mov(resource.value_reg, value_reg, span);
            self.emit_bool(true, resource.active_reg, span);
            self.emit_jmp_label(done_label, span);
            self.bind_label(missing_label);
            self.emit_using_type_error(span)?;
            self.bind_label(done_label);
        } else {
            let missing_label = self.new_label();
            let done_label = self.new_label();
            self.emit_ext_nullish_jump(ExtOp::JmpIfNullish, value_reg, done_label, span);
            self.emit_require_using_object(value_reg, span)?;
            self.emit_get_symbol_prop(resource.method_reg, value_reg, SYMBOL_DISPOSE, span)?;
            self.emit_ext_nullish_jump(
                ExtOp::JmpIfNullish,
                resource.method_reg,
                missing_label,
                span,
            );
            self.emit_require_callable(resource.method_reg, span)?;
            self.emit_mov(resource.value_reg, value_reg, span);
            self.emit_bool(true, resource.active_reg, span);
            self.emit_jmp_label(done_label, span);
            self.bind_label(missing_label);
            self.emit_using_type_error(span)?;
            self.bind_label(done_label);
        }
        self.free_temps(mark);
        Ok(())
    }

    fn emit_using_name(&mut self, value_reg: u8, atom: Atom, span: Span) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let base = self.alloc_temps(5, span)?;
        let key = self.alloc_temp(span)?;
        let flag = self.alloc_temp(span)?;
        let name_reg = self.alloc_temp(span)?;
        let object_atom = self.atoms.intern("Object");
        let object_idx = self.chunk_atom_idx(object_atom)?;
        self.emit_abx(Opcode::GetGlobalIc, base + 1, object_idx, span);
        let define_atom = self.atoms.intern("defineProperty");
        if let Some(slot) = self.ic_slot(define_atom) {
            self.emit_abc(Opcode::GetPropIc, base, base + 1, slot, span);
        } else {
            self.emit_atom_key_const(define_atom, key, span)?;
            self.emit_abc(Opcode::GetElem, base, base + 1, key, span);
        }
        self.emit_mov(base + 2, value_reg, span);
        let name_atom = self.atoms.intern("name");
        self.emit_atom_key_const(name_atom, base + 3, span)?;
        self.emit_atom_key_const(atom, name_reg, span)?;
        self.emit_abx(Opcode::NewObject, base + 4, 0, span);
        let value_atom = self.atoms.intern("value");
        self.emit_atom_key_const(value_atom, key, span)?;
        self.emit_abc(Opcode::SetElem, base + 4, key, name_reg, span);
        let configurable_atom = self.atoms.intern("configurable");
        self.emit_atom_key_const(configurable_atom, key, span)?;
        self.emit_bool(true, flag, span);
        self.emit_abc(Opcode::SetElem, base + 4, key, flag, span);
        self.emit_abc(Opcode::Call, base, 3, 0, span);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_get_symbol_prop(
        &mut self,
        dst: u8,
        object: u8,
        symbol: SymbolId,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let key = self.alloc_temp(span)?;
        self.emit_const_value(key, Value::from_symbol(symbol), span)?;
        self.emit_abc(Opcode::GetElem, dst, object, key, span);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_require_using_object(&mut self, reg: u8, span: Span) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let kind = self.alloc_temp(span)?;
        let key = self.alloc_temp(span)?;
        let cmp = self.alloc_temp(span)?;
        self.emit_ext(ExtOp::TypeOf, kind as u16, reg as u32, span);
        let ok = self.new_label();
        for name in ["object", "function"] {
            let atom = self.atoms.intern(name);
            self.emit_atom_key_const(atom, key, span)?;
            self.emit_abc(Opcode::StrictEq, cmp, kind, key, span);
            self.emit_jmp_if_true_label(cmp, ok, span);
        }
        self.emit_using_type_error(span)?;
        self.bind_label(ok);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_require_callable(&mut self, reg: u8, span: Span) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let kind = self.alloc_temp(span)?;
        let key = self.alloc_temp(span)?;
        let cmp = self.alloc_temp(span)?;
        self.emit_ext(ExtOp::TypeOf, kind as u16, reg as u32, span);
        let atom = self.atoms.intern("function");
        self.emit_atom_key_const(atom, key, span)?;
        self.emit_abc(Opcode::StrictEq, cmp, kind, key, span);
        let ok = self.new_label();
        self.emit_jmp_if_true_label(cmp, ok, span);
        self.emit_using_type_error(span)?;
        self.bind_label(ok);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_using_type_error(&mut self, span: Span) -> Result<(), JsError> {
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

    fn emit_using_cleanup(
        &mut self,
        resources: &[UsingResource],
        state_reg: u8,
        value_reg: u8,
        error_reg: u8,
        span: Span,
    ) -> R {
        for resource in resources.iter().rev() {
            let skip = self.new_label();
            self.emit_jmp_if_false_label(resource.active_reg, skip, span);
            let try_start = self.new_label();
            self.bind_label(try_start);
            let mark = self.temp_mark();
            let result_reg = self.alloc_temp(span)?;
            if resource.is_async {
                let call_label = self.new_label();
                let result_label = self.new_label();
                let undef = self.alloc_temp(span)?;
                let cmp = self.alloc_temp(span)?;
                self.emit_load_prim(PrimKind::Undefined, undef, span);
                self.emit_abc(Opcode::StrictEq, cmp, resource.method_reg, undef, span);
                self.emit_jmp_if_false_label(cmp, call_label, span);
                self.emit_undefined(result_reg, span);
                self.emit_jmp_label(result_label, span);
                self.bind_label(call_label);
                self.emit_using_call(*resource, result_reg, span)?;
                self.bind_label(result_label);
                let keep_result = self.new_label();
                self.emit_jmp_if_true_label(resource.async_hint_reg, keep_result, span);
                self.emit_undefined(result_reg, span);
                self.bind_label(keep_result);
                self.emit_ext(ExtOp::Await, result_reg as u16, result_reg as u32, span);
            } else {
                self.emit_using_call(*resource, result_reg, span)?;
            }
            self.free_temps(mark);
            let try_end = self.new_label();
            self.bind_label(try_end);
            let handler = self.new_label();
            let after = self.new_label();
            self.ctx_mut().handlers_pending.push(PendingHandler {
                try_start,
                try_end,
                handler,
                catch_reg: error_reg,
                is_finally: false,
            });
            self.emit_jmp_label(after, span);
            self.bind_label(handler);
            self.emit_using_merge_error(state_reg, value_reg, error_reg, span)?;
            self.bind_label(after);
            self.bind_label(skip);
        }
        Ok(())
    }

    fn emit_using_call(
        &mut self,
        resource: UsingResource,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let base = self.alloc_temps(2, span)?;
        self.emit_mov(base, resource.method_reg, span);
        self.emit_mov(base + 1, resource.value_reg, span);
        self.emit_abc(Opcode::Call, base, 0, 0, span);
        self.emit_mov(dst, base, span);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_using_merge_error(
        &mut self,
        state_reg: u8,
        value_reg: u8,
        error_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let is_throw = self.new_label();
        let done = self.new_label();
        let tmp = self.alloc_temp(span)?;
        let cmp = self.alloc_temp(span)?;
        self.emit_number(tmp, f64::from(STATE_THROW), span)?;
        self.emit_abc(Opcode::StrictEq, cmp, state_reg, tmp, span);
        self.emit_jmp_if_true_label(cmp, is_throw, span);
        self.emit_mov(value_reg, error_reg, span);
        self.emit_number(state_reg, f64::from(STATE_THROW), span)?;
        self.emit_jmp_label(done, span);
        self.bind_label(is_throw);
        let base = self.alloc_temps(3, span)?;
        let atom = self.atoms.intern("SuppressedError");
        let idx = self.chunk_atom_idx(atom)?;
        self.emit_abx(Opcode::GetGlobalIc, base, idx, span);
        self.emit_mov(base + 1, error_reg, span);
        self.emit_mov(base + 2, value_reg, span);
        self.emit_abc(Opcode::Construct, base, 2, 0, span);
        self.emit_mov(value_reg, base, span);
        self.bind_label(done);
        self.free_temps(mark);
        Ok(())
    }

    pub(super) fn emit_finalizer_return(&mut self, ctx: &Ctx, value: u8, span: Span) -> R {
        let Some(frame) = ctx.finalizers.last() else {
            self.emit_abx(Opcode::Return, value, 0, span);
            return Ok(());
        };
        let (state_reg, dest_reg, finally_label) =
            (frame.state_reg, frame.value_reg, frame.finally_label);
        self.emit_mov(dest_reg, value, span);
        self.emit_number(state_reg, f64::from(STATE_RETURN), span)?;
        self.emit_jmp_label(finally_label, span);
        Ok(())
    }

    pub(super) fn emit_finalizer_jump(
        &mut self,
        ctx: &mut Ctx,
        index: usize,
        cont: bool,
        span: Span,
    ) -> R {
        let slot = index * 2 + usize::from(cont);
        let crossed = ctx
            .finalizers
            .iter()
            .rposition(|frame| index < frame.break_base);
        if let Some(pos) = crossed {
            let frame = &mut ctx.finalizers[pos];
            if !frame.jumps.contains(&slot) {
                frame.jumps.push(slot);
            }
            let (state_reg, finally_label) = (frame.state_reg, frame.finally_label);
            self.emit_number(state_reg, f64::from(STATE_JUMP_BASE + slot as i32), span)?;
            self.emit_jmp_label(finally_label, span);
            return Ok(());
        }
        let Some(&(_, brk, next)) = self.ctx().break_stack.get(index) else {
            return Err(JsError::syntax("illegal break or continue target", span));
        };
        self.emit_jmp_label(if cont { next } else { brk }, span);
        Ok(())
    }

    pub(super) fn compile_throw(&mut self, arg: ExprId, span: Span) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let reg = self.alloc_temp(span)?;
        self.compile_expr_to(arg, reg)?;
        self.emit_ext(ExtOp::Throw, reg as u16, 0, span);
        self.free_temps(mark);
        Ok(())
    }

    pub(super) fn compile_return(&mut self, arg: ExprId, span: Span, ctx: &Ctx) -> R {
        let finalized = ctx.finalizers.last().map(|frame| frame.value_reg);
        if arg.is_none() && finalized.is_none() {
            self.emit_abx(Opcode::Return, 0, RETURN_UNDEFINED, span);
            return Ok(());
        }
        let mark = self.temp_mark();
        let reg = match finalized {
            Some(reg) => reg,
            None => self.alloc_temp(span)?,
        };
        let async_gen = self.ctx().flags & (ChunkFlags::GENERATOR | ChunkFlags::ASYNC)
            == (ChunkFlags::GENERATOR | ChunkFlags::ASYNC);
        if arg.is_none() {
            self.emit_undefined(reg, span);
        } else if !async_gen && let Some(local) = self.try_direct_local(arg)? {
            if finalized.is_some() {
                self.emit_mov(reg, local, span);
            } else {
                self.emit_abx(Opcode::Return, local, 0, span);
                self.free_temps(mark);
                return Ok(());
            }
        } else {
            self.compile_expr_to(arg, reg)?;
            if async_gen {
                self.emit_ext(ExtOp::Await, u16::from(reg), u32::from(reg), span);
            }
        }
        self.free_temps(mark);
        if finalized.is_some() {
            return self.emit_finalizer_return(ctx, reg, span);
        }
        self.emit_abx(Opcode::Return, reg, 0, span);
        Ok(())
    }

    pub(super) fn compile_break_continue(
        &mut self,
        lbl: Option<Atom>,
        is_cont: bool,
        span: Span,
        ctx: &mut Ctx,
    ) -> R {
        let stack_index = self
            .ctx()
            .break_stack
            .iter()
            .enumerate()
            .rev()
            .find(|(_, (name, _, cont))| {
                lbl.is_none_or(|atom| *name == Some(atom)) && (!is_cont || *cont != usize::MAX)
            })
            .map(|(index, _)| index)
            .ok_or_else(|| JsError::syntax("illegal break or continue target", span))?;
        self.close_exited_scopes(stack_index, span);
        self.emit_finalizer_jump(ctx, stack_index, is_cont, span)
    }

    fn emit_using_dispatch(
        &mut self,
        ctx: &mut Ctx,
        frame: &FinalizerFrame,
        state_reg: u8,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let tmp = self.alloc_temp(span)?;
        let cmp = self.alloc_temp(span)?;
        self.emit_number(tmp, f64::from(STATE_RETURN), span)?;
        self.emit_abc(Opcode::StrictEq, cmp, state_reg, tmp, span);
        let skip = self.new_label();
        self.emit_jmp_if_false_label(cmp, skip, span);
        self.emit_finalizer_return(ctx, value_reg, span)?;
        self.bind_label(skip);
        self.emit_number(tmp, f64::from(STATE_THROW), span)?;
        self.emit_abc(Opcode::StrictEq, cmp, state_reg, tmp, span);
        let skip = self.new_label();
        self.emit_jmp_if_false_label(cmp, skip, span);
        self.emit_ext(ExtOp::Throw, value_reg as u16, 0, span);
        self.bind_label(skip);
        for &slot in &frame.jumps {
            self.emit_number(tmp, f64::from(STATE_JUMP_BASE + slot as i32), span)?;
            self.emit_abc(Opcode::StrictEq, cmp, state_reg, tmp, span);
            let skip = self.new_label();
            self.emit_jmp_if_false_label(cmp, skip, span);
            self.emit_finalizer_jump(ctx, slot / 2, slot % 2 == 1, span)?;
            self.bind_label(skip);
        }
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
    fn using_disposes_in_reverse_order_on_exit() {
        let result = run(r#"
            var log = [];
            function resource(name) {
              return { [Symbol.dispose]() { log.push(name); } };
            }
            function f() {
              using a = resource("a"), b = resource("b");
              return "ret";
            }
            f();
            log.join(",");
            "#);
        assert_eq!(result, "b,a");
    }

    #[test]
    fn using_chains_disposal_and_body_errors() {
        let result = run(r#"
            var e1 = new Error("one");
            var e2 = new Error("two");
            var e3 = new Error("three");
            var result = "";
            try {
              using a = { [Symbol.dispose]() { throw e1; } };
              using b = { [Symbol.dispose]() { throw e2; } };
              throw e3;
            } catch (error) {
              result = String([
                error instanceof SuppressedError,
                error.error === e1,
                error.suppressed.error === e2,
                error.suppressed.suppressed === e3,
              ]);
            }
            result;
            "#);
        assert_eq!(result, "true,true,true,true");
    }

    #[test]
    fn using_rejects_invalid_resources() {
        let result = run(r#"
            var out = [];
            for (var init of [1, {}, { [Symbol.dispose]: 1 }]) {
              try {
                (function () { using x = init; })();
                out.push("ok");
              } catch (error) {
                out.push(error instanceof TypeError);
              }
            }
            String(out);
            "#);
        assert_eq!(result, "true,true,true");
    }

    #[test]
    fn await_using_sync_dispose_ignores_pending_result() {
        let first = r#"
            async function f() {
              var r = "pending";
              await using x = { [Symbol.dispose]: function () { return Promise.resolve(); } };
              r = "done";
            }
            f();
            "ok";
            "#;
        assert_eq!(run(first), "ok");
        let mut realm = crate::Realm::new().expect("realm");
        let mut host = crate::DefaultHost;
        let setup = r#"
            var done = "no";
            async function f() {
              await using x = { [Symbol.dispose]: function () { return new Promise(function () {}); } };
              done = "yes";
            }
            f();
            "#;
        realm
            .vm
            .eval_source(setup, &mut host)
            .unwrap_or_else(|error| panic!("{setup}: {error}"));
        crate::builtins::promise::drain_microtasks(&mut realm.vm, &mut host, 1024).expect("drain");
        let value = realm.vm.eval_source("done", &mut host).expect("query");
        let text = crate::vm::ops::to_string_value_with_host(&mut realm.vm, &mut host, value)
            .expect("toString");
        let id = text.as_string().expect("string");
        assert_eq!(
            String::from_utf16_lossy(&realm.vm.heap.string_code_units(id)),
            "yes"
        );
    }

    #[test]
    fn await_using_awaits_async_dispose() {
        let result = run(r#"
            var result = "";
            async function f() {
              await using r = {
                thenable: true,
                async [Symbol.asyncDispose]() {
                  result = "disposed";
                },
              };
              result = "body";
            }
            f();
            result;
            "#);
        assert_eq!(result, "disposed");
    }

    struct SourceLoader {
        source: String,
    }

    impl crate::module::runtime::ModuleSourceLoader for SourceLoader {
        fn resolve_specifier(
            &mut self,
            specifier: &str,
            _referrer: Option<&str>,
            _mod_type: Option<&str>,
        ) -> Result<String, crate::error::JsError> {
            Ok(specifier.to_owned())
        }

        fn load_source(
            &mut self,
            _url: &str,
            _mod_type: Option<&str>,
        ) -> Result<crate::module::runtime::ModuleSource, crate::error::JsError> {
            Ok(crate::module::runtime::ModuleSource::Source(
                self.source.clone(),
            ))
        }
    }

    #[test]
    fn module_root_using_disposes_on_exit() {
        let mut engine = crate::Engine::new().expect("engine");
        let mut runtime = crate::module::runtime::ModuleRuntime::new();
        let mut loader = SourceLoader {
            source: r#"
                globalThis.log = [];
                using r = { [Symbol.dispose]() { globalThis.log.push("disposed"); } };
                globalThis.log.push("body");
            "#
            .to_owned(),
        };
        runtime
            .load_and_evaluate(engine.realm_mut(), &mut loader, "entry.js")
            .expect("module");
        assert_eq!(
            engine.eval_script("globalThis.log.join(',')").expect("log"),
            "body,disposed"
        );
    }

    #[test]
    fn module_root_await_using_compiles_and_verifies() {
        let mut atoms = crate::AtomTable::new();
        let program = crate::parser::parse_module(
            "await using r = { async [Symbol.asyncDispose]() {} };",
            &mut atoms,
        )
        .expect("parse module");
        let mut heap = crate::heap::Heap::new();
        let mut chunks = crate::compiler::bytecode::ChunkArena::new();
        let id = crate::compiler::compile_module(&program, &mut heap, &mut atoms, &mut chunks)
            .expect("compile module");
        let body = chunks
            .get(id)
            .and_then(|entry| entry.as_resident())
            .expect("module body");
        crate::compiler::verify_chunk(body).expect("verify module");
    }
}
