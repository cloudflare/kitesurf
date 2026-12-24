// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Function, arrow, method, and root chunk compilation.

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::dynamic_scope::DynamicScope;
use crate::compiler::emit::{Compiler, MAX_FAST_LOCAL};
use crate::compiler::module::ModulePart;
use crate::compiler::scope::{
    analyze_lexicals, collect_block_lexicals, collect_function_vars, BindingKind, LexDecls,
};
use crate::compiler::segment::{
    check_mergeable, finish_body_buf, merge_prologue_and_body, put_buf, split_inherited_scopes,
    take_prologue_buf,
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

#[path = "arguments_map.rs"]
mod arguments_map;
#[path = "rest_use.rs"]
mod rest_use;
mod calls;

use arguments_map::ArgumentsUse;
use crate::vm::arguments::RESTRICTED_CALLEE;

struct ParamPlan {
    slot: u8,
    pat: PatId,
    kind: ParamKind,
}

enum ParamKind {
    Simple,
    Default(ExprId),
    Rest(u16),
    Destructure,
}

fn chunk_flag(flag: u16, on: bool) -> u16 {
    if on { flag } else { 0 }
}

#[inline(never)]
#[optimize(size)]
fn too_many_params_error() -> JsError {
    JsError::new(ErrorKind::InternalError, "too many function parameters")
}

#[optimize(size)]
fn stmt_terminates(arena: &AstArena, stmt: StmtId) -> bool {
    if stmt.is_none() {
        return false;
    }
    match &arena.stmt(stmt).kind {
        StmtKind::Return { .. } | StmtKind::Throw { .. } => true,
        StmtKind::Block { body } => arena
            .stmt_items(*body)
            .last()
            .is_some_and(|&inner| stmt_terminates(arena, inner)),
        StmtKind::If {
            consequent,
            alternate,
            ..
        } => {
            let mut consequent = *consequent;
            let mut alternate = *alternate;
            loop {
                if alternate.is_none() || !stmt_terminates(arena, consequent) {
                    return false;
                }
                let StmtKind::If {
                    consequent: next_consequent,
                    alternate: next_alternate,
                    ..
                } = arena.stmt(alternate).kind
                else {
                    return stmt_terminates(arena, alternate);
                };
                consequent = next_consequent;
                alternate = next_alternate;
            }
        }
        _ => false,
    }
}

impl<'a> Compiler<'a> {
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

    pub(crate) fn compile_child_empty_constructor(
        &mut self,
        parent: usize,
        derived: bool,
        fields: &[(PropKey, ExprId)],
        span: Span,
    ) -> Result<ChunkId, JsError> {
        let result = self.compile_empty_constructor(parent, derived, fields, span);
        if result.is_err() {
            self.funcs.truncate(parent + 1);
            self.cur = parent;
        }
        result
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
        self.compile_function_chunk_inner(fn_id, parent, extra_flags)
    }

    #[inline(never)]
    fn compile_function_chunk_inner(
        &mut self,
        fn_id: FnId,
        parent: usize,
        extra_flags: u16,
    ) -> Result<ChunkId, JsError> {
        let arena = self.arena;
        let func = &arena.functions[fn_id.0 as usize];
        let name = func.name.unwrap_or(Atom::INVALID);
        let params_range = func.params;
        let body_range = func.body;
        let expr_body = func.expr_body;
        let parent_strict = self.funcs[parent].strict;
        let strict = func.strict || parent_strict;
        let is_arrow = func.is_arrow;
        let span = func.span;
        let param_pats = arena.pat_items(params_range);
        let body_stmts = arena.stmt_items(body_range);
        self.push_func(Some(parent), strict, is_arrow, name);
        self.ctx_mut().body = body_range;
        self.ctx_mut().source_span = span;
        self.ctx_mut().text_span = span;
        if self.pending_lazy_plan.is_some() {
            self.apply_pending_lazy_plan();
        }
        if !body_stmts.is_empty() || !expr_body.is_none() {
            self.reserve_shared_ic_slots();
        }
        let mut flags = extra_flags
            | chunk_flag(ChunkFlags::STRICT, strict)
            | chunk_flag(ChunkFlags::ARROW, is_arrow)
            | chunk_flag(ChunkFlags::GENERATOR, func.is_generator)
            | chunk_flag(ChunkFlags::ASYNC, func.is_async);
        let parent_checks = is_arrow && self.funcs[parent].checks_uninitialized_this;
        let checks_uninitialized_this = flags & ChunkFlags::DERIVED_CTOR != 0 || parent_checks;
        let inherited_initialized = parent_checks && self.funcs[parent].this_initialized;
        self.ctx_mut().checks_uninitialized_this = checks_uninitialized_this;
        self.ctx_mut().super_call |= flags & ChunkFlags::DERIVED_CTOR != 0;
        self.ctx_mut().this_initialized = inherited_initialized;
        let scope_idx = self.push_scope_frame(0);
        self.ctx_mut().func_scope = scope_idx;
        if !is_arrow {
            self.bind_local(self.atom_this, BindingKind::Param, 0, 0, false, false)?;
        }
        flags = self.setup_function_params(fn_id, param_pats, body_stmts, flags, strict, span)?;
        self.emit_hoisted_functions(fn_id, body_stmts, span)?;
        self.setup_generator_label(fn_id);
        self.setup_constructor_prelude(fn_id, flags, checks_uninitialized_this, body_stmts, span)?;
        if !expr_body.is_none() {
            return self.compile_expression_body(fn_id, expr_body, params_range, span);
        }
        self.compile_function_body(fn_id, body_stmts, params_range, span, flags)
    }

    #[inline(never)]
    #[optimize(size)]
    fn setup_function_params(
        &mut self,
        fn_id: FnId,
        param_pats: &[PatId],
        body_stmts: &[StmtId],
        mut flags: u16,
        strict: bool,
        span: Span,
    ) -> Result<u16, JsError> {
        let arena = self.arena;
        let func = &arena.functions[fn_id.0 as usize];
        let is_arrow = func.is_arrow;
        let is_async = func.is_async;
        let is_generator = func.is_generator;
        let func_mentions_arguments = func.mentions_arguments;
        let func_has_direct_eval = func.has_direct_eval;
        let stores_new_target = !is_arrow && (func.mentions_new_target || func_has_direct_eval);
        let func_has_var = func.has_var;
        let param_count = param_pats.len() as u16;
        let simple_params = param_pats
            .iter()
            .all(|&pat| matches!(arena.pat(pat).kind, PatKind::Ident(_)));
        let spill_params =
            simple_params && param_count > 63 && !func_mentions_arguments && !func_has_direct_eval;
        if param_count > 254 && !spill_params {
            return Err(too_many_params_error());
        }
        self.ctx_mut().param_count = param_count;
        let mut plans: SmallVec<[ParamPlan; 8]> = SmallVec::with_capacity(param_pats.len());
        if spill_params {
            self.build_spill_param_plans(param_pats, param_count, span, &mut plans)?;
        } else {
            for &pat_id in param_pats {
                let slot = self.alloc_hidden_local(span)?;
                plans.push(ParamPlan {
                    slot,
                    pat: pat_id,
                    kind: ParamKind::Simple,
                });
            }
        }
        self.bind_param_plan_names(&mut plans, spill_params, span)?;
        let uses_arguments = !is_arrow && (func_mentions_arguments || func_has_direct_eval);
        let arguments_use = match uses_arguments {
            true => self.arguments_use(fn_id, &plans)?,
            false => ArgumentsUse::Object,
        };
        let indexed_arguments =
            uses_arguments && arguments_use == ArgumentsUse::Indexed && !is_generator && !is_async;
        let virtual_arguments_length = uses_arguments
            && matches!(
                arguments_use,
                ArgumentsUse::LengthOnly | ArgumentsUse::Indexed
            )
            && !is_generator
            && !is_async;
        let kept_arguments = match arguments_use {
            ArgumentsUse::Applied | ArgumentsUse::Indexed if !is_generator && !is_async => {
                self.keep_arguments(span)?
            }
            _ => 0,
        };
        self.setup_virtual_rest(fn_id, &plans, uses_arguments, spill_params, span)?;
        let new_target_reg = self.bind_new_target(stores_new_target, span)?;
        let variable_object_reg =
            self.bind_variable_object(func_has_direct_eval && !strict, span)?;
        let separate = Self::has_parameter_expressions(&plans);
        let sloppy = !strict;
        self.note_private_locals(
            fn_id,
            uses_arguments && arguments_use == ArgumentsUse::Mapped,
        );
        let mut hoisted: SmallVec<[(Atom, BindingKind); 8]> = if func_has_var {
            collect_function_vars(arena, body_stmts, sloppy)
        } else {
            SmallVec::new()
        };
        let variables = usize::from(param_count) + hoisted.len();
        if tuning::MANY_LOCALS && variables > usize::from(MAX_FAST_LOCAL) {
            self.order_by_use(fn_id, &mut hoisted);
        }
        let mut lexicals = collect_block_lexicals(arena, body_stmts);
        let eval_atom = self.atom_eval;
        analyze_lexicals(arena, body_stmts, &mut lexicals, eval_atom);
        if !is_arrow && func_has_direct_eval {
            flags |= ChunkFlags::HAS_DYNAMIC_ENV;
        }
        let mut undefined_vars: Vec<(Atom, u8, Option<u16>)> = Vec::new();
        if separate {
            flags = self.setup_separate_scope(
                flags,
                &plans,
                hoisted,
                lexicals,
                uses_arguments,
                new_target_reg,
                variable_object_reg,
                strict,
                simple_params,
                &mut undefined_vars,
                span,
            )?;
        } else {
            flags = self.setup_shared_scope(
                flags,
                &plans,
                hoisted,
                lexicals,
                uses_arguments,
                arguments_use,
                indexed_arguments,
                virtual_arguments_length,
                kept_arguments,
                new_target_reg,
                variable_object_reg,
                strict,
                simple_params,
                &mut undefined_vars,
                span,
            )?;
        }
        drop(plans);
        self.emit_undefined_vars(&undefined_vars, func, span)?;
        Ok(flags)
    }

    #[inline(never)]
    #[optimize(size)]
    fn build_spill_param_plans(
        &mut self,
        param_pats: &[PatId],
        param_count: u16,
        span: Span,
        plans: &mut SmallVec<[ParamPlan; 8]>,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        if param_count > 254 {
            let start_slot = param_count + 1;
            let f = self.ctx_mut();
            f.wide_locals_next = f.wide_locals_next.max(start_slot);
        }
        let mut copies: Vec<(u8, u16)> = Vec::new();
        for (index, &pat_id) in param_pats.iter().enumerate() {
            let PatKind::Ident(atom) = arena.pat(pat_id).kind else {
                return Err(too_many_params_error());
            };
            if index >= 255 {
                let slot = (1 + index) as u16;
                let f = self.ctx_mut();
                f.max_regs = f.max_regs.max(slot + 1);
                self.bind_param_name_slot(atom, 0, Some(slot))?;
                plans.push(ParamPlan {
                    slot: 0,
                    pat: pat_id,
                    kind: ParamKind::Simple,
                });
                continue;
            }
            let (reg, wide) = self.alloc_local_slot(span)?;
            if let Some(slot) = wide {
                copies.push(((1 + index) as u8, slot));
            }
            self.bind_param_name_slot(atom, reg, wide)?;
            plans.push(ParamPlan {
                slot: reg,
                pat: pat_id,
                kind: ParamKind::Simple,
            });
        }
        for &(src, slot) in &copies {
            self.emit_set_wide_local(src, slot, span);
        }
        Ok(())
    }

    #[inline(never)]
    #[optimize(size)]
    fn bind_param_plan_names(
        &mut self,
        plans: &mut [ParamPlan],
        spill_params: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        for (index, plan) in plans.iter_mut().enumerate() {
            let PatKind::Ident(atom) = arena.pat(plan.pat).kind else {
                self.bind_complex_param(plan, index, span)?;
                continue;
            };
            if !spill_params {
                self.bind_param_name(atom, plan.slot)?;
            }
        }
        Ok(())
    }

    #[inline(never)]
    #[optimize(size)]
    fn bind_complex_param(
        &mut self,
        plan: &mut ParamPlan,
        index: usize,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        let pat = plan.pat;
        let node = arena.pat(pat);
        match &node.kind {
            PatKind::Rest(inner) => {
                plan.kind = ParamKind::Rest(index as u16);
                self.bind_param_pat(*inner, plan.slot, span)
            }
            PatKind::Default { pat: inner, init } => {
                plan.kind = ParamKind::Default(*init);
                self.bind_param_pat(*inner, plan.slot, span)
            }
            _ => {
                plan.kind = ParamKind::Destructure;
                self.bind_pattern_names_param(pat, span)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    #[optimize(size)]
    fn setup_separate_scope(
        &mut self,
        mut flags: u16,
        plans: &[ParamPlan],
        hoisted: SmallVec<[(Atom, BindingKind); 8]>,
        lexicals: LexDecls,
        uses_arguments: bool,
        new_target_reg: Option<u8>,
        variable_object_reg: Option<u8>,
        strict: bool,
        simple_params: bool,
        undefined_vars: &mut Vec<(Atom, u8, Option<u16>)>,
        span: Span,
    ) -> Result<u16, JsError> {
        let mut resets: Vec<(u8, Option<u16>)> = Vec::new();
        let arguments_reg = self.bind_arguments_object(uses_arguments, span)?;
        if arguments_reg.is_some() {
            flags |= ChunkFlags::NEEDS_ARGUMENTS;
        }
        if arguments_reg.is_none() {
            for plan in plans {
                if let ParamKind::Rest(leading) = plan.kind {
                    self.emit_rest_entry(plan.slot, leading, span);
                }
            }
        }
        self.ctx_mut().flags = flags;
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
        let param_values = self.param_binding_regs();
        let body_scope = self.push_scope_frame(self.ctx().locals_next as u8);
        self.ctx_mut().func_scope = body_scope;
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
        Ok(flags)
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    #[optimize(size)]
    fn setup_shared_scope(
        &mut self,
        mut flags: u16,
        plans: &[ParamPlan],
        hoisted: SmallVec<[(Atom, BindingKind); 8]>,
        lexicals: LexDecls,
        uses_arguments: bool,
        arguments_use: ArgumentsUse,
        indexed_arguments: bool,
        virtual_arguments_length: bool,
        kept_arguments: u8,
        new_target_reg: Option<u8>,
        variable_object_reg: Option<u8>,
        strict: bool,
        simple_params: bool,
        undefined_vars: &mut Vec<(Atom, u8, Option<u16>)>,
        span: Span,
    ) -> Result<u16, JsError> {
        let mut resets: Vec<(u8, Option<u16>)> = Vec::new();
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
            flags |= ChunkFlags::NEEDS_ARGUMENTS;
            self.ctx_mut().kept_arguments = kept_arguments;
            if !strict && !simple_params {
                arguments_payload = RESTRICTED_CALLEE;
            } else if arguments_use == ArgumentsUse::Mapped && !strict {
                arguments_payload = self.arguments_map_payload(plans)?;
            }
        }
        self.ctx_mut().flags = flags;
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
        self.emit_params_prologue(plans, arguments_reg, span)?;
        Ok(flags)
    }

    #[inline(never)]
    #[optimize(size)]
    fn emit_hoisted_functions(
        &mut self,
        fn_id: FnId,
        body_stmts: &[StmtId],
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        if !arena.functions[fn_id.0 as usize].has_var {
            return Ok(());
        }
        let mut func_decls: SmallVec<[(Atom, FnId); 4]> = SmallVec::new();
        for &stmt in body_stmts {
            if let StmtKind::FunctionDecl { func } = &arena.stmt(stmt).kind
                && let Some(atom) = arena.functions[func.0 as usize].name
            {
                func_decls.push((atom, *func));
            }
        }
        for (atom, func_id) in func_decls {
            self.emit_hoisted_function(atom, func_id, span)?;
        }
        Ok(())
    }

    #[inline(never)]
    #[optimize(size)]
    fn setup_generator_label(&mut self, fn_id: FnId) {
        let arena = self.arena;
        if !arena.functions[fn_id.0 as usize].is_generator {
            return;
        }
        let label = self.new_label();
        self.bind_label(label);
        self.ctx_mut().body_label = Some(label);
    }

    #[inline(never)]
    #[optimize(size)]
    fn setup_constructor_prelude(
        &mut self,
        fn_id: FnId,
        flags: u16,
        checks_uninitialized_this: bool,
        body_stmts: &[StmtId],
        span: Span,
    ) -> Result<(), JsError> {
        if self.ctx().flags & ChunkFlags::CONSTRUCTOR != 0
            && !self.pending_instance_fields.is_empty()
        {
            let fields = std::mem::take(&mut self.pending_instance_fields);
            self.emit_instance_fields(&fields, span)?;
        }
        let arena = self.arena;
        let expr_body = arena.functions[fn_id.0 as usize].expr_body;
        if checks_uninitialized_this
            && flags & ChunkFlags::DERIVED_CTOR != 0
            && expr_body.is_none()
            && body_stmts
                .first()
                .is_some_and(|&stmt| Self::stmt_is_direct_super_call(arena, stmt))
        {
            self.ctx_mut().prove_this_initialized = true;
        }
        Ok(())
    }

    #[inline(never)]
    #[optimize(size)]
    fn compile_expression_body(
        &mut self,
        fn_id: FnId,
        expr_body: ExprId,
        params_range: Range,
        span: Span,
    ) -> Result<ChunkId, JsError> {
        let mark = self.temp_mark();
        if let Some(reg) = self.try_direct_local(expr_body)? {
            self.emit_abx(Opcode::Return, reg, 0, span);
        } else {
            let dst = self.alloc_temp(span)?;
            self.compile_expr_to(expr_body, dst)?;
            self.emit_abx(Opcode::Return, dst, 0, span);
        }
        self.free_temps(mark);
        let result = self.finalize_function(params_range);
        self.facts.remove(&fn_id);
        result
    }

    #[inline(never)]
    #[optimize(size)]
    fn compile_function_body(
        &mut self,
        fn_id: FnId,
        body_stmts: &[StmtId],
        params_range: Range,
        span: Span,
        flags: u16,
    ) -> Result<ChunkId, JsError> {
        let arena = self.arena;
        let func = &arena.functions[fn_id.0 as usize];
        let is_generator = func.is_generator;
        let split = !is_generator
            && !func.is_async
            && !func.has_direct_eval
            && !func.has_var
            && flags & (ChunkFlags::CONSTRUCTOR | ChunkFlags::DERIVED_CTOR) == 0;
        let result = self.compile_block_body(body_stmts, params_range, span, is_generator, split);
        self.facts.remove(&fn_id);
        result
    }

    #[optimize(size)]
    fn compile_block_body(
        &mut self,
        body_stmts: &[StmtId],
        params_range: Range,
        span: Span,
        is_generator: bool,
        split: bool,
    ) -> Result<ChunkId, JsError> {
        let mut prologue = if split {
            Some(take_prologue_buf(self.ctx_mut()))
        } else {
            None
        };
        let base_depth = self.ctx().scopes.len();
        self.compile_statements(body_stmts)?;
        if !body_stmts
            .last()
            .is_some_and(|&stmt| stmt_terminates(self.arena, stmt))
            || !crate::compiler::bytecode::entry::ends_safely_code(&self.ctx().code)
        {
            self.emit_implicit_return(is_generator, span)?;
        }
        if let Some(mut prologue) = prologue.take() {
            let mut body = finish_body_buf(self.ctx_mut(), base_depth);
            split_inherited_scopes(&mut prologue, &mut body);
            debug_assert!(check_mergeable(&prologue, &body).is_ok());
            let merged = merge_prologue_and_body(prologue, body);
            put_buf(self.ctx_mut(), merged);
        }
        self.finalize_function(params_range)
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

    /// Builds a minimal constructor chunk for classes without an explicit ctor.
    #[optimize(size)]
    pub(crate) fn compile_empty_constructor(
        &mut self,
        parent: usize,
        derived: bool,
        fields: &[(PropKey, ExprId)],
        span: Span,
    ) -> Result<ChunkId, JsError> {
        self.push_func(
            Some(parent),
            self.funcs[parent].strict,
            false,
            Atom::INVALID,
        );
        self.ctx_mut().source_span = span;
        let kind = if derived {
            ChunkFlags::DERIVED_CTOR
        } else {
            ChunkFlags::CONSTRUCTOR
        };
        let flags = kind | chunk_flag(ChunkFlags::STRICT, self.funcs[parent].strict);
        self.ctx_mut().flags = flags;
        let scope_idx = self.push_scope_frame(0);
        self.ctx_mut().func_scope = scope_idx;
        self.bind_local(self.atom_this, BindingKind::Param, 0, 0, false, false)?;
        if !derived && !fields.is_empty() {
            self.emit_instance_fields(fields, span)?;
        }
        let mark = self.temp_mark();
        let dst = self.alloc_temp(span)?;
        self.emit_undefined(dst, span);
        self.emit_abx(Opcode::Return, dst, 0, span);
        self.free_temps(mark);
        self.finalize_current()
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

    /// Compiles the root script or module chunk.
    #[inline(always)]
    pub(crate) fn compile_root(
        &mut self,
        program: &Program,
        module: Option<ModulePart>,
        strict: bool,
    ) -> Result<ChunkId, JsError> {
        let name = self.atoms.intern(match module {
            Some(_) => "module",
            None => "script",
        });
        let strict_flag = strict || program.strict;
        self.push_func(None, strict_flag, false, name);
        self.ctx_mut().source_span = Span::new(0, u32::MAX);
        if !program.statements().is_empty() {
            self.reserve_shared_ic_slots();
        }
        let mut flags = 0u16;
        if strict_flag {
            flags |= ChunkFlags::STRICT;
        }
        self.ctx_mut().flags = flags;
        let scope_idx = self.push_scope_frame(0);
        self.ctx_mut().func_scope = scope_idx;
        self.bind_local(self.atom_this, BindingKind::Param, 0, 0, false, false)?;
        if let Some(part) = module {
            self.compile_module_root(program, part)?;
        } else {
            self.compile_script_root(program)?;
        }
        self.finalize_current()
    }

    #[inline(always)]
    fn compile_script_root(&mut self, program: &Program) -> Result<(), JsError> {
        let arena = self.arena;
        let stmts = program.statements();
        let span = Span::new(0, 0);
        let sloppy = !self.ctx().strict;
        let hoisted = collect_function_vars(arena, stmts, sloppy);
        for (atom, kind) in hoisted {
            if self.local_binding(atom).is_some() {
                continue;
            }
            self.bind_local(atom, kind, 0, 0, false, true)?;
            let idx = self.chunk_atom_idx(atom)?;
            let function = u16::from(kind == BindingKind::Function);
            self.emit_ext(ExtOp::DeclareGlobalVar, function, idx as u32, span);
        }
        let lexicals = collect_block_lexicals(arena, stmts);
        for decl in lexicals {
            if decl.kind == BindingKind::Function || self.local_binding(decl.atom).is_some() {
                continue;
            }
            self.bind_local(decl.atom, decl.kind, 0, decl.init_pos, false, true)?;
            let idx = self.chunk_atom_idx(decl.atom)?;
            let constant = u16::from(decl.kind == BindingKind::Const);
            self.emit_ext(ExtOp::DeclareGlobalLex, constant, idx as u32, span);
        }
        let mut func_decls: SmallVec<[(Atom, FnId); 8]> = SmallVec::new();
        for &stmt in stmts.iter().rev() {
            if let StmtKind::FunctionDecl { func } = &arena.stmt(stmt).kind {
                let node = &arena.functions[func.0 as usize];
                if let Some(atom) = node.name
                    && !func_decls.iter().any(|&(name, _)| name == atom)
                {
                    func_decls.push((atom, *func));
                }
            }
        }
        for (atom, func_id) in func_decls.into_iter().rev() {
            self.emit_hoisted_global_function(atom, func_id, span)?;
        }
        self.compile_completion_body(stmts)
    }

    fn emit_hoisted_global_function(
        &mut self,
        atom: Atom,
        func_id: FnId,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let tmp = self.alloc_temp(span)?;
        self.compile_closure_into(func_id, tmp, span)?;
        let idx = self.chunk_atom_idx(atom)?;
        self.emit_ext(ExtOp::SetGlobalIc, tmp as u16, idx as u32, span);
        self.free_temps(mark);
        Ok(())
    }
}
