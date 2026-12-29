// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Function, arrow, method, and root chunk compilation.

use alloc::boxed::Box;
use alloc::vec::Vec;

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::buffers::PendingChunk;
use crate::compiler::bytecode::*;
use crate::compiler::dynamic_scope::DynamicScope;
use crate::compiler::emit::{Compiler, MAX_FAST_LOCAL};
use crate::compiler::expr::unwrap_paren;
use crate::compiler::scope::{
    analyze_lexicals, collect_block_lexicals, collect_function_vars, BindingKind,
};
use crate::parser::PError as JsError;
use crate::error::{ErrorKind, Span};
use crate::parser::ast::*;
use crate::tuning;
use crate::value::ChunkId;

#[path = "direct_eval.rs"]
mod direct_eval;

#[path = "func_params.rs"]
mod func_params;

mod calls;

use crate::compiler::analyze::{ArgumentsUse, analyze_function};
use crate::vm::arguments::RESTRICTED_CALLEE;

pub(crate) struct ParamPlan {
    pub(crate) slot: u8,
    pub(crate) pat: PatId,
    pub(crate) kind: ParamKind,
}

pub(crate) enum ParamKind {
    Simple,
    Default(ExprId),
    Rest(u16),
    Destructure,
}

fn chunk_flag(flag: u16, on: bool) -> u16 {
    if on { flag } else { 0 }
}

fn has_block_lexical_decls(arena: &AstArena, stmts: &[StmtId]) -> bool {
    stmts.iter().any(|&id| {
        !id.is_none()
            && match &arena.stmt(id).kind {
                StmtKind::VarDecl { kind, .. } => *kind != VarKind::Var,
                StmtKind::ClassDecl { .. } => true,
                _ => false,
            }
    })
}

struct FunctionHeader<'a> {
    name: Atom,
    body_range: Range,
    body_stmts: &'a [StmtId],
    is_expr_body: bool,
    strict: bool,
    is_arrow: bool,
    is_async: bool,
    is_generator: bool,
    span: Span,
    func_mentions_arguments: bool,
    func_has_direct_eval: bool,
    stores_new_target: bool,
    func_has_var: bool,
    param_pats: &'a [PatId],
    param_count: u16,
    simple_params: bool,
    uses_arguments: bool,
}

fn too_many_params() -> JsError {
    JsError::new(ErrorKind::InternalError, "too many function parameters")
}

fn decode_function_header<'a>(
    arena: &'a AstArena,
    fn_id: FnId,
    parent_strict: bool,
) -> Result<FunctionHeader<'a>, JsError> {
    let func = &arena.functions[fn_id.0 as usize];
    let (body_range, body_stmts, is_expr_body) = match func.body(arena) {
        FunctionBody::Stmts { range, stmts } => (range, stmts, false),
        FunctionBody::Expr(_) => (Range::EMPTY, &[][..], true),
        FunctionBody::Preparsed { .. } => {
            debug_assert!(false, "setup_function_body called on a preparsed function");
            (Range::EMPTY, &[][..], false)
        }
    };
    let is_arrow = func.is_arrow;
    let func_has_direct_eval = func.has_direct_eval;
    let param_pats = arena.pat_items(func.params);
    if param_pats.len() > crate::compiler::bytecode::MAX_PARAM_COUNT {
        return Err(too_many_params());
    }
    let param_count = u16::try_from(param_pats.len()).map_err(|_| too_many_params())?;
    let simple_params = param_pats
        .iter()
        .all(|&pat| matches!(arena.pat(pat).kind, PatKind::Ident(_)));
    Ok(FunctionHeader {
        name: func.name.unwrap_or(Atom::INVALID),
        body_range,
        body_stmts,
        is_expr_body,
        strict: func.strict || parent_strict,
        is_arrow,
        is_async: func.is_async,
        is_generator: func.is_generator,
        span: func.span,
        func_mentions_arguments: func.mentions_arguments,
        func_has_direct_eval,
        stores_new_target: !is_arrow && (func.mentions_new_target || func_has_direct_eval),
        func_has_var: func.has_var,
        param_pats,
        param_count,
        simple_params,
        uses_arguments: !is_arrow && (func.mentions_arguments || func_has_direct_eval),
    })
}

impl<'a> Compiler<'a> {
    fn is_pure_param_default(&self, expr: ExprId) -> bool {
        let id = unwrap_paren(self.arena, expr);
        match &self.arena.expr(id).kind {
            ExprKind::Number(_)
            | ExprKind::BigInt(_)
            | ExprKind::String(_)
            | ExprKind::Boolean(_)
            | ExprKind::Null => true,
            ExprKind::Unary {
                op: UnaryOp::Plus | UnaryOp::Minus,
                arg,
            } => {
                let inner = unwrap_paren(self.arena, *arg);
                matches!(self.arena.expr(inner).kind, ExprKind::Number(_))
            }
            _ => false,
        }
    }

    /// Compiles a function expression into `dst` via `NewClosure`.
    #[optimize(size)]
    pub(crate) fn emit_function_expr(
        &mut self,
        expr: ExprId,
        func: FnId,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        if let Some(name) = self.arena.functions[func.0 as usize].name {
            let mark = self.temp_mark();
            let reg = self.alloc_temp(span)?;
            let name_scope = self.push_scope_frame(reg);
            self.bind_local(name, BindingKind::FunctionName, reg, 0, false, false)?;
            self.compile_closure_into(func, reg, span)?;
            self.emit_closure_default_name(expr, reg, span)?;
            self.emit_scope_close_if_captured(name_scope, reg, span);
            self.emit_mov(dst, reg, span);
            self.pop_scope_frame();
            self.free_temps(mark);
            return Ok(());
        }
        self.compile_closure_into(func, dst, span)?;
        self.emit_closure_default_name(expr, dst, span)
    }

    pub(crate) fn compile_closure_into(
        &mut self,
        fn_id: FnId,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        self.compile_closure_flags(fn_id, dst, 0, span)
    }

    #[inline(always)]
    pub(crate) fn compile_closure_flags(
        &mut self,
        fn_id: FnId,
        dst: u8,
        extra_flags: u16,
        span: Span,
    ) -> Result<(), JsError> {
        let parent = self.cur;
        let child_id = self.compile_child_function(fn_id, parent, extra_flags)?;
        let child_idx = self.push_child_chunk(child_id)?;
        self.emit_new_closure(dst, child_idx, span);
        Ok(())
    }

    pub(crate) fn push_child_chunk(&mut self, chunk_id: ChunkId) -> Result<u16, JsError> {
        let f = self.ctx_mut();
        if f.child_chunks.len() >= u16::MAX as usize {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "child chunk table overflow",
            ));
        }
        let idx = f.child_chunks.len() as u16;
        f.child_chunks.push(chunk_id);
        Ok(idx)
    }

    pub(crate) fn compile_function_chunk(
        &mut self,
        fn_id: FnId,
        parent: usize,
        extra_flags: u16,
    ) -> Result<ChunkId, JsError> {
        let _guard = crate::nesting::guard()?;
        self.compile_function_chunk_inner(fn_id, Some(parent), extra_flags, false)
    }

    pub(crate) fn compile_function_chunk_with_fields(
        &mut self,
        fn_id: FnId,
        parent: usize,
        extra_flags: u16,
        init_fields: bool,
    ) -> Result<ChunkId, JsError> {
        let _guard = crate::nesting::guard()?;
        self.compile_function_chunk_inner(fn_id, Some(parent), extra_flags, init_fields)
    }

    pub(crate) fn compile_root_function(&mut self, fn_id: FnId) -> Result<ChunkId, JsError> {
        let _guard = crate::nesting::guard()?;
        self.compile_function_chunk_inner(fn_id, None, 0, false)
    }

    #[inline(never)]
    fn compile_function_chunk_inner(
        &mut self,
        fn_id: FnId,
        parent: Option<usize>,
        extra_flags: u16,
        init_fields: bool,
    ) -> Result<ChunkId, JsError> {
        let func = &self.arena.functions[fn_id.0 as usize];
        let params_range = func.params;
        let body = func.body(self.arena);
        let is_generator = func.is_generator;
        let span = func.span;
        if let Err(err) = self.setup_function_body(fn_id, parent, extra_flags, init_fields) {
            self.facts.remove(&fn_id);
            return Err(err);
        }
        let result = match body {
            FunctionBody::Expr(expr_body) => self.compile_expr_body(expr_body, params_range, span),
            FunctionBody::Stmts { stmts, .. } => {
                self.compile_block_body(stmts, params_range, span, is_generator)
            }
            FunctionBody::Preparsed { .. } => {
                debug_assert!(
                    false,
                    "compile_function_body called on a preparsed function"
                );
                self.compile_block_body(&[], params_range, span, is_generator)
            }
        };
        self.facts.remove(&fn_id);
        result
    }

    #[inline]
    fn setup_function_body(
        &mut self,
        fn_id: FnId,
        parent: Option<usize>,
        extra_flags: u16,
        init_fields: bool,
    ) -> Result<(), JsError> {
        let parent_strict = parent.is_some_and(|p| self.funcs[p].strict);
        let h = decode_function_header(self.arena, fn_id, parent_strict)?;
        let fast = h.simple_params
            && h.param_count <= 63
            && !h.uses_arguments
            && !h.stores_new_target
            && !h.func_has_direct_eval
            && !h.is_generator
            && extra_flags & (ChunkFlags::CONSTRUCTOR | ChunkFlags::DERIVED_CTOR) == 0
            && !init_fields
            && (h.is_expr_body
                || (!h.func_has_var && !has_block_lexical_decls(self.arena, h.body_stmts)));
        if !fast {
            return self.setup_function_body_full(fn_id, parent, extra_flags, init_fields, h);
        }
        let arena = self.arena;
        self.push_func(parent, h.strict, h.is_arrow, h.name);
        self.ctx_mut().body = h.body_range;
        self.ctx_mut().source_span = h.span;
        if self.pending_lazy_plan.is_some() {
            self.apply_pending_lazy_plan();
        }
        let flags = extra_flags
            | chunk_flag(ChunkFlags::STRICT, h.strict)
            | chunk_flag(ChunkFlags::ARROW, h.is_arrow)
            | chunk_flag(ChunkFlags::GENERATOR, h.is_generator)
            | chunk_flag(ChunkFlags::ASYNC, h.is_async);
        let parent_checks =
            h.is_arrow && parent.is_some_and(|p| self.funcs[p].checks_uninitialized_this);
        let checks_uninitialized_this = flags & ChunkFlags::DERIVED_CTOR != 0 || parent_checks;
        let inherited_initialized =
            parent_checks && parent.is_some_and(|p| self.funcs[p].this_initialized);
        let f = self.ctx_mut();
        f.flags = flags;
        f.checks_uninitialized_this = checks_uninitialized_this;
        f.this_initialized = inherited_initialized;
        f.param_count = h.param_count;
        let scope_idx = self.init_root_scope(0);
        self.ctx_mut().func_scope = scope_idx;
        if !h.is_arrow {
            self.bind_local(self.atom_this, BindingKind::Param, 0, 0, false, false)?;
        }
        let single = h.param_pats.len() == 1;
        for &pat_id in h.param_pats {
            let PatKind::Ident(atom) = arena.pat(pat_id).kind else {
                return Err(JsError::new(
                    ErrorKind::InternalError,
                    "too many function parameters",
                ));
            };
            let slot = self.alloc_hidden_local(h.span)?;
            if single {
                self.bind_local(atom, BindingKind::Param, slot, 0, false, false)?;
            } else {
                self.bind_param_name(atom, slot)?;
            }
        }
        self.note_private_locals(fn_id, false);
        Ok(())
    }

    #[inline(never)]
    fn setup_function_body_full(
        &mut self,
        fn_id: FnId,
        parent: Option<usize>,
        extra_flags: u16,
        init_fields: bool,
        h: FunctionHeader<'_>,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        self.push_func(parent, h.strict, h.is_arrow, h.name);
        self.ctx_mut().body = h.body_range;
        self.ctx_mut().source_span = h.span;
        if self.pending_lazy_plan.is_some() {
            self.apply_pending_lazy_plan();
        }
        let mut flags = extra_flags
            | chunk_flag(ChunkFlags::STRICT, h.strict)
            | chunk_flag(ChunkFlags::ARROW, h.is_arrow)
            | chunk_flag(ChunkFlags::GENERATOR, h.is_generator)
            | chunk_flag(ChunkFlags::ASYNC, h.is_async);
        let parent_checks =
            h.is_arrow && parent.is_some_and(|p| self.funcs[p].checks_uninitialized_this);
        let checks_uninitialized_this = flags & ChunkFlags::DERIVED_CTOR != 0 || parent_checks;
        let inherited_initialized =
            parent_checks && parent.is_some_and(|p| self.funcs[p].this_initialized);
        self.ctx_mut().checks_uninitialized_this = checks_uninitialized_this;
        self.ctx_mut().super_call |= flags & ChunkFlags::DERIVED_CTOR != 0;
        self.ctx_mut().this_initialized = inherited_initialized;
        self.ctx_mut().flags = flags;
        self.ctx_mut().init_fields = init_fields;
        let scope_idx = self.init_root_scope(0);
        self.ctx_mut().func_scope = scope_idx;
        if !h.is_arrow {
            self.bind_local(self.atom_this, BindingKind::Param, 0, 0, false, false)?;
        }
        // Base constructors initialize instance fields before parameter defaults run.
        // Emitting at pc 0 keeps the code ahead of jump resolution and verification.
        if init_fields && flags & ChunkFlags::CONSTRUCTOR != 0 {
            self.emit_ext(ExtOp::InitFields, 0, 0, h.span);
        }
        let param_count = h.param_count;
        let spill_params = h.simple_params
            && param_count > 63
            && !h.func_mentions_arguments
            && !h.func_has_direct_eval;
        if param_count > 254 && !spill_params {
            return Err(too_many_params());
        }
        self.ctx_mut().param_count = param_count;
        let plain_params = h.simple_params && !spill_params;
        let mut plans: Vec<ParamPlan> = Vec::new();
        if plain_params && !h.uses_arguments {
            for &pat_id in h.param_pats {
                let PatKind::Ident(atom) = self.arena.pat(pat_id).kind else {
                    return Err(too_many_params());
                };
                let slot = self.alloc_hidden_local(h.span)?;
                self.bind_param_name(atom, slot)?;
            }
        } else {
            if spill_params {
                if param_count > 254 {
                    let start_slot = param_count.checked_add(1).ok_or_else(too_many_params)?;
                    let f = self.ctx_mut();
                    f.wide_locals_next = f.wide_locals_next.max(start_slot);
                }
                let mut copies: Vec<(u8, u16)> = Vec::new();
                for (index, &pat_id) in h.param_pats.iter().enumerate() {
                    let PatKind::Ident(atom) = self.arena.pat(pat_id).kind else {
                        return Err(too_many_params());
                    };
                    if index >= 255 {
                        let slot = u16::try_from(1 + index).map_err(|_| too_many_params())?;
                        let max_regs = slot.checked_add(1).ok_or_else(too_many_params)?;
                        let f = self.ctx_mut();
                        f.max_regs = f.max_regs.max(max_regs);
                        self.bind_param_name_slot(atom, 0, Some(slot))?;
                        plans.push(ParamPlan {
                            slot: 0,
                            pat: pat_id,
                            kind: ParamKind::Simple,
                        });
                        continue;
                    }
                    let (reg, wide) = self.alloc_local_slot(h.span)?;
                    if let Some(slot) = wide {
                        let copy = u8::try_from(1 + index).map_err(|_| too_many_params())?;
                        copies.push((copy, slot));
                    }
                    self.bind_param_name_slot(atom, reg, wide)?;
                    plans.push(ParamPlan {
                        slot: reg,
                        pat: pat_id,
                        kind: ParamKind::Simple,
                    });
                }
                for &(src, slot) in &copies {
                    self.emit_set_wide_local(src, slot, h.span);
                }
            } else {
                for &pat_id in h.param_pats {
                    let slot = self.alloc_hidden_local(h.span)?;
                    plans.push(ParamPlan {
                        slot,
                        pat: pat_id,
                        kind: ParamKind::Simple,
                    });
                }
            }
            for (index, plan) in plans.iter_mut().enumerate() {
                let pat = plan.pat;
                let node = self.arena.pat(pat);
                if spill_params && matches!(node.kind, PatKind::Ident(_)) {
                    continue;
                }
                match &node.kind {
                    PatKind::Ident(atom) => {
                        plan.kind = ParamKind::Simple;
                        self.bind_param_name(*atom, plan.slot)?;
                    }
                    PatKind::Rest(inner) => {
                        plan.kind =
                            ParamKind::Rest(u16::try_from(index).map_err(|_| too_many_params())?);
                        self.bind_param_pat(*inner, plan.slot, h.span)?;
                    }
                    PatKind::Default { pat: inner, init } => {
                        plan.kind = ParamKind::Default(*init);
                        self.bind_param_pat(*inner, plan.slot, h.span)?;
                    }
                    _ => {
                        plan.kind = ParamKind::Destructure;
                        self.bind_pattern_names_param(pat, h.span)?;
                    }
                }
            }
        }
        let arguments_use = match h.uses_arguments {
            true => analyze_function(self, fn_id, Some(&plans[..]), None)?
                .arguments
                .unwrap_or(ArgumentsUse::Object),
            false => ArgumentsUse::Object,
        };
        let kept_arguments = match arguments_use {
            ArgumentsUse::Applied | ArgumentsUse::Indexed if !h.is_generator && !h.is_async => {
                self.keep_arguments(h.span)?
            }
            _ => 0,
        };
        if !plain_params {
            self.setup_virtual_rest(fn_id, &plans, h.uses_arguments, spill_params, h.span)?;
        }
        let new_target_reg = self.bind_new_target(h.stores_new_target, h.span)?;
        let variable_object_reg =
            self.bind_variable_object(h.func_has_direct_eval && !h.strict, h.span)?;
        let pure_params = self.bind_body_and_emit_undefined(
            fn_id,
            &h,
            &plans,
            arguments_use,
            kept_arguments,
            new_target_reg,
            variable_object_reg,
            &mut flags,
            h.span,
        )?;
        drop(plans);
        let mut func_decls: SmallVec<[(Atom, FnId); 4]> = SmallVec::new();
        if h.func_has_var {
            for &stmt in h.body_stmts {
                if let StmtKind::FunctionDecl { func } = &arena.stmt(stmt).kind
                    && let Some(atom) = arena.functions[func.0 as usize].name
                {
                    func_decls.push((atom, *func));
                }
            }
        }
        for &(atom, func_id) in &func_decls {
            self.emit_hoisted_function(atom, func_id, h.span)?;
        }
        if h.is_generator && (!pure_params || !func_decls.is_empty()) {
            let label = self.new_label();
            self.bind_label(label);
            self.ctx_mut().body_label = Some(label);
        }
        if checks_uninitialized_this
            && flags & ChunkFlags::DERIVED_CTOR != 0
            && !h.is_expr_body
            && h.body_stmts
                .first()
                .is_some_and(|&stmt| Self::stmt_is_direct_super_call(arena, stmt))
        {
            self.ctx_mut().prove_this_initialized = true;
        }
        Ok(())
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn bind_body_and_emit_undefined(
        &mut self,
        fn_id: FnId,
        h: &FunctionHeader<'_>,
        plans: &[ParamPlan],
        arguments_use: ArgumentsUse,
        kept_arguments: u8,
        new_target_reg: Option<u8>,
        variable_object_reg: Option<u8>,
        flags: &mut u16,
        span: Span,
    ) -> Result<bool, JsError> {
        let arena = self.arena;
        let func = &arena.functions[fn_id.0 as usize];
        let strict = h.strict;
        let is_arrow = h.is_arrow;
        let is_generator = h.is_generator;
        let is_async = h.is_async;
        let simple_params = h.simple_params;
        let uses_arguments = h.uses_arguments;
        let body_stmts = h.body_stmts;
        let param_count = h.param_count;
        let spill_params = simple_params
            && param_count > 63
            && !h.func_mentions_arguments
            && !h.func_has_direct_eval;
        let plain_params = simple_params && !spill_params;
        let indexed_arguments =
            uses_arguments && arguments_use == ArgumentsUse::Indexed && !is_generator && !is_async;
        let virtual_arguments_length = uses_arguments
            && matches!(
                arguments_use,
                ArgumentsUse::LengthOnly | ArgumentsUse::Indexed
            )
            && !is_generator
            && !is_async;
        let separate = Self::has_parameter_expressions(plans);
        let sloppy = !strict;
        self.note_private_locals(
            fn_id,
            uses_arguments && arguments_use == ArgumentsUse::Mapped,
        );
        let mut hoisted: SmallVec<[(Atom, BindingKind); 8]> = if h.func_has_var {
            collect_function_vars(arena, body_stmts, sloppy)
        } else {
            SmallVec::new()
        };
        let variables = usize::from(param_count) + hoisted.len();
        if tuning::MANY_LOCALS && variables > usize::from(MAX_FAST_LOCAL) {
            self.order_by_use(fn_id, &mut hoisted);
        }
        let mut undefined_vars: Vec<(Atom, u8, Option<u16>)> = Vec::new();
        let mut resets: Vec<(u8, Option<u16>)> = Vec::new();
        let mut lexicals = if body_stmts.is_empty() || !has_block_lexical_decls(arena, body_stmts) {
            SmallVec::new()
        } else {
            collect_block_lexicals(arena, body_stmts)
        };
        let eval_atom = self.atom_eval;
        if !lexicals.is_empty() {
            analyze_lexicals(arena, body_stmts, &mut lexicals, eval_atom);
        }
        if !is_arrow && h.func_has_direct_eval {
            *flags |= ChunkFlags::HAS_DYNAMIC_ENV;
        }
        if separate {
            let arguments_reg = self.bind_arguments_object(uses_arguments, span)?;
            if arguments_reg.is_some() {
                *flags |= ChunkFlags::NEEDS_ARGUMENTS;
            }
            if arguments_reg.is_none() {
                for plan in plans {
                    if let ParamKind::Rest(leading) = plan.kind {
                        self.emit_rest_entry(plan.slot, leading, span);
                    }
                }
            }
            self.ctx_mut().flags = *flags;
            let restricted = arguments_reg.is_some() && !strict && !simple_params;
            self.emit_call_objects(
                arguments_reg,
                new_target_reg,
                variable_object_reg,
                if restricted { RESTRICTED_CALLEE } else { 0 },
                span,
            );
            self.push_variable_object_scope(variable_object_reg);
            self.emit_params_prologue(plans, arguments_reg, span)?;
            let has_body_bindings = !hoisted.is_empty() || !lexicals.is_empty();
            let param_values = if hoisted.is_empty() {
                Vec::new()
            } else {
                self.param_binding_regs()
            };
            if has_body_bindings {
                let body_scope = self.push_scope_frame(self.ctx().locals_next as u8);
                self.ctx_mut().func_scope = body_scope;
            } else {
                self.invalidate_snapshot(self.cur);
            }
            for (atom, kind) in hoisted {
                let (reg, wide) = self.alloc_local_slot(span)?;
                self.bind_local_slot(atom, kind, reg, wide, 0, false, false)?;
                if let Some(&(_, param_reg)) = param_values.iter().find(|(name, _)| *name == atom) {
                    match wide {
                        Some(slot) => self.emit_set_wide_local(param_reg, slot, span),
                        None => self.emit_mov(reg, param_reg, span),
                    }
                } else if kind == BindingKind::Var {
                    undefined_vars.push((atom, reg, wide));
                }
            }
            for decl in lexicals {
                if decl.kind == BindingKind::Function {
                    continue;
                }
                let needs_tdz = decl.needs_tdz;
                let (reg, wide) = self.alloc_local_slot(span)?;
                self.bind_local_slot(
                    decl.atom,
                    decl.kind,
                    reg,
                    wide,
                    decl.init_pos,
                    needs_tdz,
                    false,
                )?;
                if needs_tdz {
                    resets.push((reg, wide));
                }
            }
            for &(reg, wide) in resets.iter() {
                self.emit_reset_local(reg, wide, span)?;
            }
        } else {
            for (atom, kind) in self.without_own_object(hoisted, uses_arguments) {
                if self.local_binding(atom).is_some() {
                    continue;
                }
                let (reg, wide) = self.alloc_local_slot(span)?;
                self.bind_local_slot(atom, kind, reg, wide, 0, false, false)?;
                if kind == BindingKind::Var {
                    undefined_vars.push((atom, reg, wide));
                }
            }
            for decl in lexicals {
                if decl.kind == BindingKind::Function || self.local_binding(decl.atom).is_some() {
                    continue;
                }
                let needs_tdz = decl.needs_tdz;
                let (reg, wide) = self.alloc_local_slot(span)?;
                self.bind_local_slot(
                    decl.atom,
                    decl.kind,
                    reg,
                    wide,
                    decl.init_pos,
                    needs_tdz,
                    false,
                )?;
                if needs_tdz {
                    resets.push((reg, wide));
                }
            }
            let arguments_reg = if indexed_arguments {
                let len_reg = self.alloc_hidden_local(span)?;
                self.ctx_mut().arguments_length_reg = Some(len_reg);
                self.bind_arguments_object(true, span)?
            } else if virtual_arguments_length {
                let reg = self.alloc_hidden_local(span)?;
                self.ctx_mut().arguments_length_reg = Some(reg);
                None
            } else {
                self.bind_arguments_object(uses_arguments, span)?
            };
            let mut arguments_payload = 0;
            if arguments_reg.is_some() {
                *flags |= ChunkFlags::NEEDS_ARGUMENTS;
                self.ctx_mut().kept_arguments = kept_arguments;
                if !strict && !simple_params {
                    arguments_payload = RESTRICTED_CALLEE;
                } else if arguments_use == ArgumentsUse::Mapped && !strict {
                    arguments_payload = self.arguments_map_payload(plans)?;
                }
            }
            self.ctx_mut().flags = *flags;
            self.emit_call_objects(
                arguments_reg,
                new_target_reg,
                variable_object_reg,
                arguments_payload,
                span,
            );
            for &(reg, wide) in resets.iter() {
                self.emit_reset_local(reg, wide, span)?;
            }
            self.push_variable_object_scope(variable_object_reg);
            if !plain_params {
                self.emit_params_prologue(plans, arguments_reg, span)?;
            }
        }
        let pure_params = is_generator
            && !spill_params
            && !uses_arguments
            && !h.stores_new_target
            && !h.func_has_direct_eval
            && plans.iter().all(|plan| match plan.kind {
                ParamKind::Simple => true,
                ParamKind::Default(init) => {
                    matches!(
                        self.arena.pat(plan.pat).kind,
                        PatKind::Default { pat: inner, .. }
                            if matches!(self.arena.pat(inner).kind, PatKind::Ident(_))
                    ) && self.is_pure_param_default(init)
                }
                _ => false,
            });
        if !undefined_vars.is_empty() {
            self.emit_undefined_vars(&undefined_vars, func, span)?;
        }
        Ok(pure_params)
    }

    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn compile_function_chunk_pending(
        &mut self,
        fn_id: FnId,
        parent: usize,
        extra_flags: u16,
        init_fields: bool,
        pre_ptrs: (usize, usize, usize),
    ) -> Result<Box<PendingChunk>, JsError> {
        let _guard = crate::nesting::guard()?;
        let arena = self.arena;
        let func = &arena.functions[fn_id.0 as usize];
        let params_range = func.params;
        let body = func.body(arena);
        let is_generator = func.is_generator;
        let span = func.span;
        if let Err(err) = self.setup_function_body(fn_id, Some(parent), extra_flags, init_fields) {
            self.facts.remove(&fn_id);
            return Err(err);
        }
        let result = match body {
            FunctionBody::Expr(expr_body) => self.compile_expr_body_raw(expr_body, span),
            FunctionBody::Stmts { stmts, .. } => {
                self.compile_block_body_raw(stmts, span, is_generator)
            }
            FunctionBody::Preparsed { .. } => Err(JsError::new(
                ErrorKind::InternalError,
                "function body was skipped",
            )),
        };
        self.facts.remove(&fn_id);
        result?;
        let length =
            u16::try_from(self.function_length(params_range)).map_err(|_| too_many_params())?;
        let func = self.funcs.pop().ok_or_else(|| {
            JsError::new(ErrorKind::InternalError, "missing active compiler frame")
        })?;
        self.snapshot_cache.truncate(self.funcs.len());
        self.cur = func.parent.unwrap_or(0);
        Ok(Box::new(PendingChunk {
            func,
            length: Some(length),
            pre_ptrs,
        }))
    }

    #[inline(never)]
    #[optimize(size)]
    fn compile_expr_body(
        &mut self,
        expr_body: ExprId,
        params_range: Range,
        span: Span,
    ) -> Result<ChunkId, JsError> {
        self.compile_expr_body_raw(expr_body, span)?;
        self.finalize_function(params_range)
    }

    #[inline(never)]
    #[optimize(size)]
    fn compile_expr_body_raw(&mut self, expr_body: ExprId, span: Span) -> Result<(), JsError> {
        self.compile_return_expr(expr_body, span)
    }

    #[inline(never)]
    #[optimize(size)]
    fn compile_block_body(
        &mut self,
        body_stmts: &[StmtId],
        params_range: Range,
        span: Span,
        is_generator: bool,
    ) -> Result<ChunkId, JsError> {
        self.compile_block_body_raw(body_stmts, span, is_generator)?;
        self.finalize_function(params_range)
    }

    #[inline(never)]
    #[optimize(size)]
    fn compile_block_body_raw(
        &mut self,
        body_stmts: &[StmtId],
        span: Span,
        is_generator: bool,
    ) -> Result<(), JsError> {
        self.compile_statements(body_stmts)?;
        let needs_return = !body_stmts
            .last()
            .is_some_and(|&stmt| super::stmt::stmt_terminates(self.arena, stmt))
            || !self.ctx().ends_safely();
        if needs_return {
            self.emit_implicit_return(is_generator, span)?;
        }
        Ok(())
    }

    fn bind_param_pat(&mut self, pat: PatId, slot: u8, span: Span) -> Result<(), JsError> {
        if let PatKind::Ident(atom) = self.arena.pat(pat).kind {
            self.bind_param_name(atom, slot)
        } else {
            self.bind_pattern_names_param(pat, span)
        }
    }

    fn push_variable_object_scope(&mut self, reg: Option<u8>) {
        let Some(reg) = reg else { return };
        let cur = self.cur;
        self.funcs[cur]
            .dynamic_scopes
            .push(DynamicScope { reg, frame: 0 });
    }

    /// Builds a minimal constructor chunk for classes without an explicit constructor.
    /// Emits SuperConstruct and InitFields up front so verification checks final code.
    #[optimize(size)]
    pub(crate) fn compile_empty_constructor(
        &mut self,
        parent: usize,
        derived: bool,
        has_fields: bool,
        span: Span,
    ) -> Result<ChunkId, JsError> {
        let kind = if derived {
            ChunkFlags::DERIVED_CTOR
        } else {
            ChunkFlags::CONSTRUCTOR
        };
        let load_undef = encode_abx(Opcode::LoadPrim, 1, PrimKind::Undefined as u16);
        let ret = encode_abx(Opcode::Return, 1, 0);
        let init = encode_abx(Opcode::Ext, ExtOp::InitFields as u8, 0);
        let (code, scan_bits): (Box<[u32]>, u8) = match (derived, has_fields) {
            (true, true) => (
                Box::from([
                    encode_abx(Opcode::Ext, ExtOp::SuperConstruct as u8, 0),
                    0,
                    init,
                    0,
                    load_undef,
                    ret,
                ]),
                crate::compiler::bytecode::entry::SCAN_NEW_TARGET,
            ),
            (false, true) => (Box::from([init, 0, load_undef, ret]), 0),
            (_, false) => (Box::from([load_undef, ret]), 0),
        };
        let flags = kind
            | chunk_flag(ChunkFlags::STRICT, self.funcs[parent].strict)
            | crate::compiler::bytecode::entry::flags_from_scan(scan_bits);
        let span_buf = [span; 6];
        let (spans, span_index) = SpanTable::pack_indexed(&span_buf[..code.len()]);
        let cold = ChunkBody::pack_cold(
            Vec::new(),
            Box::default(),
            Vec::new(),
            Box::default(),
            span_index,
            0,
        );
        let body = ChunkBody {
            name: Atom::INVALID,
            inferred_name: Atom::INVALID,
            flags: ChunkFlags(flags),
            param_count: 0,
            length: 0,
            max_regs: 2,
            code,
            consts: Vec::new(),
            ics: Box::default(),
            ic_atoms: Box::default(),
            pics: Box::default(),
            upvalues: Vec::new(),
            spans,
            source_span: span,
            cold,
            expected_slots: 0,
            ctor_samples: 0,
            source_id: 0,
        };
        let body = crate::compiler::bytecode::VerifiedChunkBody::verify_inner(body)?;
        debug_assert_eq!(
            crate::compiler::bytecode::entry::scan_code(&body.code),
            Some(scan_bits)
        );
        Ok(self.chunks.push(body))
    }

    pub(crate) fn emit_hoisted_function(
        &mut self,
        atom: Atom,
        func_id: FnId,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let tmp = self.alloc_temp(span)?;
        self.compile_closure_into(func_id, tmp, span)?;
        self.store_name(atom, tmp, span)?;
        self.free_temps(mark);
        Ok(())
    }
}
