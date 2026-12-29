// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Explicit Resource Management lowering: `using` and `await using`.

use alloc::vec::Vec;

use crate::atom::Atom;
use crate::builtins::symbol::{SYMBOL_ASYNC_DISPOSE, SYMBOL_DISPOSE};
use crate::compiler::bytecode::*;
use crate::compiler::emit::{Compiler, PendingHandler};
use crate::compiler::module::ModItem;
use crate::compiler::scope::collect_block_lexicals;
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::*;

use super::{
    BlockExit, Ctx, FinalizerFrame, R, STATE_JUMP_BASE, STATE_NORMAL, STATE_RETURN, STATE_THROW,
    stmt_terminates,
};

const USING_TYPES: &[&str] = &["object", "function"];
const CALLABLE: &[&str] = &["function"];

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

/// State for a using scope whose protected region is being compiled.
pub(super) struct UsingEnter {
    throw_reg: u8,
    error_reg: u8,
    try_end: usize,
    trap_label: usize,
    saved_locals: u16,
    saved_wide: u16,
    capture_base: u32,
}

/// A compile-time using scope frame tracked alongside finalizers.
pub(super) struct UsingScope {
    pub resources: Vec<UsingResource>,
}

#[optimize(size)]
pub(super) fn collect_using_stmt_entries(arena: &AstArena, stmts: &[StmtId]) -> Vec<UsingEntry> {
    let mut out = Vec::new();
    for &stmt in stmts {
        if let StmtKind::VarDecl { kind, decls } = &arena.stmt(stmt).kind {
            out.extend(collect_using_range_entries(arena, *kind, *decls));
        }
    }
    out
}

#[optimize(size)]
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
    #[optimize(size)]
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
        for item in items {
            match item {
                ModItem::Stmt(stmt) => {
                    if !self.emit_module_var_decl(*stmt, span)? {
                        self.compile_stmt_with(*stmt, &mut ctx)?;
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
        if let Some(enter) = enter {
            self.finish_using_scope(&mut ctx, enter, span)?;
        }
        Ok(())
    }

    #[optimize(size)]
    pub(super) fn prepare_using_scope(
        &mut self,
        ctx: &mut Ctx,
        entries: &[UsingEntry],
        span: Span,
    ) -> Result<Vec<UsingResource>, JsError> {
        let mut resources = Vec::with_capacity(entries.len());
        for entry in entries {
            let base = self.alloc_hidden_locals(4, span)?;
            let (value_reg, method_reg, active_reg, async_hint_reg) =
                (base, base + 1, base + 2, base + 3);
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
        Ok(resources)
    }

    #[optimize(size)]
    pub(super) fn reset_prepared_using(&mut self, resources: Option<&[UsingResource]>, span: Span) {
        let Some(resources) = resources else {
            return;
        };
        for resource in resources {
            self.emit_bool(false, resource.active_reg, span);
        }
    }

    #[optimize(size)]
    pub(super) fn enter_using_scope(
        &mut self,
        ctx: &mut Ctx,
        entries: &[UsingEntry],
        span: Span,
    ) -> Result<UsingEnter, JsError> {
        let resources = self.prepare_using_scope(ctx, entries, span)?;
        self.reset_prepared_using(Some(resources.as_slice()), span);
        self.enter_prepared_using_scope(ctx, span)
    }

    /// Opens the finalizer trap shared by a `using` scope and an async iterator loop. The state
    /// register starts normal and the handler runs the finalizer on a throw. Returns the try
    /// start, try end, trap and finally labels.
    #[optimize(size)]
    pub(super) fn open_finalizer_trap(
        &mut self,
        ctx: &mut Ctx,
        state_reg: u8,
        value_reg: u8,
        throw_reg: u8,
        span: Span,
    ) -> Result<(usize, usize, usize, usize), JsError> {
        self.emit_number(state_reg, f64::from(STATE_NORMAL), span)?;
        let try_start = self.new_label();
        let try_end = self.new_label();
        let trap_label = self.new_label();
        let finally_label = self.new_label();
        self.push_finalizer(ctx, state_reg, value_reg, finally_label);
        self.push_handler(try_start, try_end, trap_label, throw_reg);
        Ok((try_start, try_end, trap_label, finally_label))
    }

    #[optimize(size)]
    pub(super) fn enter_prepared_using_scope(
        &mut self,
        ctx: &mut Ctx,
        span: Span,
    ) -> Result<UsingEnter, JsError> {
        let saved_locals = self.ctx().locals_next;
        let saved_wide = self.ctx().wide_locals_next;
        let capture_base = self.ctx().capture_events;
        let base = self.alloc_hidden_locals(4, span)?;
        let (state_reg, value_reg, throw_reg, error_reg) = (base, base + 1, base + 2, base + 3);
        let (try_start, try_end, trap_label, _) =
            self.open_finalizer_trap(ctx, state_reg, value_reg, throw_reg, span)?;
        self.bind_label(try_start);
        Ok(UsingEnter {
            throw_reg,
            error_reg,
            try_end,
            trap_label,
            saved_locals,
            saved_wide,
            capture_base,
        })
    }

    #[optimize(size)]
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
        let (state_reg, value_reg, finally_label) =
            (frame.state_reg, frame.value_reg, frame.finally_label);
        self.bind_label(enter.try_end);
        self.emit_jmp_label(finally_label, span);
        self.bind_label(enter.trap_label);
        self.emit_mov(value_reg, enter.throw_reg, span);
        self.emit_number(state_reg, f64::from(STATE_THROW), span)?;
        self.emit_jmp_label(finally_label, span);
        self.bind_label(finally_label);
        if self.ctx().capture_events != enter.capture_base {
            self.close_upvalues_from(enter.saved_locals, enter.saved_wide, span);
        }
        self.emit_using_cleanup(
            &scope.resources,
            state_reg,
            value_reg,
            enter.error_reg,
            span,
        )?;
        self.emit_finalizer_dispatch(ctx, &frame, span)?;
        // Anchor the dispatch skip label on a real instruction; function.rs emits Return if needed.
        self.emit_ext(ExtOp::Nop, 0, 0, span);
        Ok(())
    }

    #[optimize(size)]
    pub(super) fn compile_for_body_with_using(
        &mut self,
        ctx: &mut Ctx,
        body: StmtId,
        has_using: bool,
        span: Span,
    ) -> R {
        if !has_using {
            return self.compile_stmt_with(body, ctx);
        }
        let enter = self.enter_prepared_using_scope(ctx, span)?;
        let result = self.compile_stmt_with(body, ctx);
        if result.is_ok() {
            self.finish_using_scope(ctx, enter, span)?;
        }
        result
    }

    #[optimize(size)]
    fn resource_for_pat(&self, ctx: &Ctx, pat: PatId) -> Option<UsingResource> {
        ctx.using_scopes
            .last()?
            .resources
            .iter()
            .find(|resource| resource.pat == pat)
            .copied()
    }

    #[optimize(size)]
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

    #[optimize(size)]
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

    #[optimize(size)]
    fn emit_using_record(
        &mut self,
        resource: UsingResource,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let (dst_value, method, active, hint) = (
            resource.value_reg,
            resource.method_reg,
            resource.active_reg,
            resource.async_hint_reg,
        );
        if resource.is_async {
            let nullish_label = self.new_label();
            let async_label = self.new_label();
            let check_label = self.new_label();
            let missing_label = self.new_label();
            let done_label = self.new_label();
            self.emit_ext_nullish_jump(ExtOp::JmpIfNullish, value_reg, nullish_label, span);
            self.emit_require_typeof(value_reg, USING_TYPES, KnownError::NotDisposable, span)?;
            self.emit_symbol_prop(method, value_reg, SYMBOL_ASYNC_DISPOSE, span)?;
            self.emit_ext_nullish_jump(ExtOp::JmpIfNotNullish, method, async_label, span);
            self.emit_symbol_prop(method, value_reg, SYMBOL_DISPOSE, span)?;
            self.emit_ext_nullish_jump(ExtOp::JmpIfNullish, method, missing_label, span);
            self.emit_bool(false, hint, span);
            self.emit_jmp_label(check_label, span);
            self.bind_label(async_label);
            self.emit_bool(true, hint, span);
            self.bind_label(check_label);
            self.emit_require_typeof(method, CALLABLE, KnownError::NoDisposeMethod, span)?;
            self.emit_mov(dst_value, value_reg, span);
            self.emit_bool(true, active, span);
            self.emit_jmp_label(done_label, span);
            self.bind_label(nullish_label);
            self.emit_undefined(method, span);
            self.emit_bool(true, hint, span);
            self.emit_mov(dst_value, value_reg, span);
            self.emit_bool(true, active, span);
            self.emit_jmp_label(done_label, span);
            self.bind_label(missing_label);
            self.emit_throw_known(KnownError::NoDisposeMethod, 0, span);
            self.bind_label(done_label);
        } else {
            let missing_label = self.new_label();
            let done_label = self.new_label();
            self.emit_ext_nullish_jump(ExtOp::JmpIfNullish, value_reg, done_label, span);
            self.emit_require_typeof(value_reg, USING_TYPES, KnownError::NotDisposable, span)?;
            self.emit_symbol_prop(method, value_reg, SYMBOL_DISPOSE, span)?;
            self.emit_ext_nullish_jump(ExtOp::JmpIfNullish, method, missing_label, span);
            self.emit_require_typeof(method, CALLABLE, KnownError::NoDisposeMethod, span)?;
            self.emit_mov(dst_value, value_reg, span);
            self.emit_bool(true, active, span);
            self.emit_jmp_label(done_label, span);
            self.bind_label(missing_label);
            self.emit_throw_known(KnownError::NoDisposeMethod, 0, span);
            self.bind_label(done_label);
        }
        Ok(())
    }

    #[optimize(size)]
    fn emit_using_name(&mut self, value_reg: u8, atom: Atom, span: Span) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let base = self.alloc_temps(8, span)?;
        let (key, flag, name_reg) = (base + 5, base + 6, base + 7);
        let raw = self.atoms.intern("Object");
        let object_atom = self.global_atom(raw);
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
        self.emit_abc(Opcode::Call, base, 3, 0, span.point());
        self.free_temps(mark);
        Ok(())
    }

    #[optimize(size)]
    fn emit_require_typeof(
        &mut self,
        reg: u8,
        names: &[&str],
        error: KnownError,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let kind = self.alloc_temp(span)?;
        let key = self.alloc_temp(span)?;
        let cmp = self.alloc_temp(span)?;
        self.emit_ext(ExtOp::TypeOf, kind as u16, reg as u32, span);
        let ok = self.new_label();
        for &name in names {
            let atom = self.atoms.intern(name);
            self.emit_atom_key_const(atom, key, span)?;
            self.emit_abc(Opcode::StrictEq, cmp, kind, key, span);
            self.emit_jmp_if_true_label(cmp, ok, span);
        }
        self.emit_throw_known(error, 0, span);
        self.bind_label(ok);
        self.free_temps(mark);
        Ok(())
    }

    #[optimize(size)]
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
                self.emit_call_zero(result_reg, resource.method_reg, resource.value_reg, span)?;
                self.bind_label(result_label);
                let keep_result = self.new_label();
                self.emit_jmp_if_true_label(resource.async_hint_reg, keep_result, span);
                self.emit_undefined(result_reg, span);
                self.bind_label(keep_result);
                self.emit_await_op(result_reg, result_reg, span);
            } else {
                self.emit_call_zero(result_reg, resource.method_reg, resource.value_reg, span)?;
            }
            self.free_temps(mark);
            let try_end = self.new_label();
            self.bind_label(try_end);
            let handler = self.new_label();
            let after = self.new_label();
            self.push_handler(try_start, try_end, handler, error_reg);
            self.emit_jmp_label(after, span);
            self.bind_label(handler);
            let merge_mark = self.temp_mark();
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
            let raw = self.atoms.intern("SuppressedError");
            let atom = self.global_atom(raw);
            let idx = self.chunk_atom_idx(atom)?;
            self.emit_abx(Opcode::GetGlobalIc, base, idx, span);
            self.emit_mov(base + 1, error_reg, span);
            self.emit_mov(base + 2, value_reg, span);
            self.emit_abc(Opcode::Construct, base, 2, 0, span);
            self.emit_mov(value_reg, base, span);
            self.bind_label(done);
            self.free_temps(merge_mark);
            self.bind_label(after);
            self.bind_label(skip);
        }
        Ok(())
    }

    #[optimize(size)]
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

    #[optimize(size)]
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

    #[inline(never)]
    #[optimize(size)]
    fn enter_block_lexical_scope(
        &mut self,
        stmts: &[StmtId],
        span: Span,
    ) -> Result<Option<BlockExit>, JsError> {
        let mut decls = collect_block_lexicals(self.arena, stmts);
        if decls.is_empty() {
            return Ok(None);
        }
        self.enter_lexical_scope(stmts, &mut decls, span).map(Some)
    }

    #[inline(never)]
    #[optimize(size)]
    pub(super) fn compile_scoped_block_with(
        &mut self,
        stmts: &[StmtId],
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let using_entries = collect_using_stmt_entries(self.arena, stmts);
        let exit = self.enter_block_lexical_scope(stmts, span)?;
        if exit.is_none() && using_entries.is_empty() {
            return self.compile_statements_with(stmts, ctx);
        }
        let using_enter = if using_entries.is_empty() {
            None
        } else {
            Some(self.enter_using_scope(ctx, &using_entries, span)?)
        };
        let result = self.compile_statements_with(stmts, ctx);
        let result = match using_enter {
            Some(using_enter) if result.is_ok() => self.finish_using_scope(ctx, using_enter, span),
            _ => result,
        };
        if let Some(exit) = exit {
            let terminated = stmts
                .last()
                .is_some_and(|&stmt| stmt_terminates(self.arena, stmt));
            if terminated {
                self.pop_scope_frame();
            } else {
                self.leave_lexical_scope(exit, span);
            }
        }
        result
    }

    #[inline(never)]
    #[optimize(size)]
    pub(super) fn compile_return(&mut self, arg: ExprId, span: Span, ctx: &Ctx) -> R {
        let finalized = ctx.finalizers.last().map(|frame| frame.value_reg);
        if arg.is_none() && finalized.is_none() {
            self.emit_abx(Opcode::Return, 0, RETURN_UNDEFINED, span);
            return Ok(());
        }
        let async_gen = self.ctx().flags & (ChunkFlags::GENERATOR | ChunkFlags::ASYNC)
            == (ChunkFlags::GENERATOR | ChunkFlags::ASYNC);
        if !arg.is_none() && finalized.is_none() && !async_gen {
            return self.compile_return_expr(arg, span);
        }
        let mark = self.temp_mark();
        let reg = match finalized {
            Some(reg) => reg,
            None => self.alloc_temp(span)?,
        };
        if arg.is_none() {
            self.emit_undefined(reg, span);
        } else if !async_gen && let Some(local) = self.try_direct_local(arg)? {
            self.emit_mov(reg, local, span);
        } else {
            self.compile_expr_to(arg, reg)?;
            if async_gen {
                self.emit_await_op(reg, reg, span);
            }
        }
        self.free_temps(mark);
        if finalized.is_some() {
            return self.emit_finalizer_return(ctx, reg, span);
        }
        self.emit_abx(Opcode::Return, reg, 0, span);
        Ok(())
    }

    #[inline(never)]
    #[optimize(size)]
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

    #[optimize(size)]
    pub(crate) fn push_handler(
        &mut self,
        try_start: usize,
        try_end: usize,
        handler: usize,
        catch_reg: u8,
    ) {
        self.ctx_mut().handlers_pending.push(PendingHandler {
            try_start,
            try_end,
            handler,
            catch_reg,
            is_finally: false,
        });
    }

    #[optimize(size)]
    pub(super) fn emit_finalizer_dispatch(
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
}

#[cfg(test)]
mod tests {
    use alloc::borrow::ToOwned;
    use alloc::string::String;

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
