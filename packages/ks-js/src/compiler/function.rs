// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Function, arrow, method, and root chunk compilation.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::scope::{
    body_has_dynamic_env, collect_block_lexicals, collect_function_vars, first_ref_before,
    mentions_atom, pattern_names, BindingKind,
};
use crate::error::{ErrorKind, JsError, Span};
use crate::parser::ast::*;
use crate::value::ChunkId;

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

impl<'a> Compiler<'a> {
    pub(crate) fn is_method_call(&self, callee: ExprId) -> bool {
        let ExprKind::Member {
            property: MemberProp::Ident(_),
            optional: false,
            object,
            ..
        } = self.arena.expr(callee).kind
        else {
            return false;
        };
        !matches!(self.arena.expr(object).kind, ExprKind::Super)
    }

    pub(crate) fn emit_method_window(
        &mut self,
        callee: ExprId,
        args: Range,
        span: Span,
    ) -> Result<u8, JsError> {
        let argc = self.arena.expr_items(args).len() as u16;
        let base = self.alloc_temps(2 + argc, span)?;
        self.fill_method_window(base, callee, args, span)?;
        Ok(base)
    }

    fn last_scratch_matches(&self, dst: u8) -> bool {
        u16::from(dst) + 1 == self.ctx().locals_next + self.ctx().temp_live
    }

    fn fill_method_window(
        &mut self,
        base: u8,
        callee: ExprId,
        args: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let arg_ids = self.arena.expr_items(args).to_vec();
        let argc = arg_ids.len() as u16;
        let ExprKind::Member {
            object, property, ..
        } = self.arena.expr(callee).kind
        else {
            return Err(JsError::new(ErrorKind::InternalError, "not a method call"));
        };
        let MemberProp::Ident(atom) = property else {
            return Err(JsError::new(ErrorKind::InternalError, "not a method call"));
        };
        self.compile_expr_to(object, base + 1)?;
        let slot = self.ic_slot(atom);
        if slot.is_none() {
            let mark = self.temp_mark();
            let key = self.alloc_temp(span)?;
            self.emit_atom_key_const(atom, key, span)?;
            self.emit_abc(Opcode::GetElem, base, base + 1, key, span);
            self.free_temps(mark);
        }
        for (index, &arg) in arg_ids.iter().enumerate() {
            self.compile_expr_to(arg, base + 2 + index as u8)?;
        }
        match slot {
            Some(slot) => self.emit_abc(Opcode::CallMethodIc, base, argc as u8, slot, span),
            None => self.emit_abc(Opcode::Call, base, argc as u8, 0, span),
        }
        Ok(())
    }

    pub(crate) fn emit_call_into(
        &mut self,
        dst: u8,
        callee: ExprId,
        args: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let node = self.arena.expr(callee);
        if matches!(node.kind, ExprKind::Super) {
            return self.emit_super_call(dst, args, span);
        }
        if self.is_method_call(callee) {
            let mark = self.temp_mark();
            let argc = self.arena.expr_items(args).len() as u16;
            let base = if self.last_scratch_matches(dst) {
                self.alloc_temps(1 + argc, span)?;
                dst
            } else {
                self.alloc_temps(2 + argc, span)?
            };
            let result = self.fill_method_window(base, callee, args, span);
            if result.is_ok() && base != dst {
                self.emit_mov(dst, base, span);
            }
            self.free_temps(mark);
            return result;
        }
        if let ExprKind::Member {
            object,
            property: MemberProp::Ident(atom),
            optional: false,
        } = node.kind
            && matches!(self.arena.expr(object).kind, ExprKind::Super)
        {
            return self.emit_super_method_call(dst, atom, args, span);
        }
        let arg_ids = self.arena.expr_items(args).to_vec();
        let argc = arg_ids.len() as u16;
        let mark = self.temp_mark();
        let base = if self.last_scratch_matches(dst) {
            self.alloc_temps(1 + argc, span)?;
            dst
        } else {
            self.alloc_temps(2 + argc, span)?
        };
        let result = self.emit_plain_call_window(base, argc, callee, &arg_ids, span);
        if result.is_ok() && base != dst {
            self.emit_mov(dst, base, span);
        }
        self.free_temps(mark);
        result
    }

    fn emit_plain_call_window(
        &mut self,
        base: u8,
        argc: u16,
        callee: ExprId,
        arg_ids: &[ExprId],
        span: Span,
    ) -> Result<(), JsError> {
        let is_direct_eval = match self.arena.expr(callee).kind {
            ExprKind::Identifier(atom) if atom == self.atom_eval => {
                matches!(
                    self.resolve_name(atom)?,
                    crate::compiler::scope::Resolved::Global
                )
            }
            _ => false,
        };
        self.compile_expr_to(callee, base)?;
        self.emit_undefined(base + 1, span);
        for (index, &arg) in arg_ids.iter().enumerate() {
            self.compile_expr_to(arg, base + 2 + index as u8)?;
        }
        if is_direct_eval {
            self.emit_ext(
                ExtOp::CallDirectEval,
                base as u16,
                base as u32 | ((argc as u32) << 8),
                span,
            );
        } else {
            self.emit_abc(Opcode::Call, base, argc as u8, 0, span);
        }
        Ok(())
    }

    fn emit_super_call(&mut self, dst: u8, args: Range, span: Span) -> Result<(), JsError> {
        let arg_ids = self.arena.expr_items(args).to_vec();
        let argc = arg_ids.len() as u16;
        let mark = self.temp_mark();
        let base = self.alloc_temps(argc.max(1), span)?;
        for (index, &arg) in arg_ids.iter().enumerate() {
            self.compile_expr_to(arg, base + index as u8)?;
        }
        let payload = base as u32 | ((argc as u32) << 8);
        self.emit_ext(ExtOp::SuperConstruct, dst as u16, payload, span);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_super_method_call(
        &mut self,
        dst: u8,
        atom: Atom,
        args: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let arg_ids = self.arena.expr_items(args).to_vec();
        let argc = arg_ids.len() as u16;
        let mark = self.temp_mark();
        let base = self.alloc_temps(2 + argc, span)?;
        self.emit_this(base + 1, span)?;
        let atom_idx = self.chunk_atom_idx(atom)?;
        let payload = (base + 1) as u32 | ((atom_idx as u32) << 8);
        self.emit_ext(ExtOp::GetSuperProp, base as u16, payload, span);
        for (index, &arg) in arg_ids.iter().enumerate() {
            self.compile_expr_to(arg, base + 2 + index as u8)?;
        }
        self.emit_abc(Opcode::Call, base, argc as u8, 0, span);
        self.emit_mov(dst, base, span);
        self.free_temps(mark);
        Ok(())
    }

    pub(crate) fn emit_new(
        &mut self,
        dst: u8,
        callee: ExprId,
        args: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let arg_ids = self.arena.expr_items(args).to_vec();
        let argc = arg_ids.len() as u16;
        let has_spread = arg_ids
            .iter()
            .any(|id| matches!(self.arena.expr(*id).kind, ExprKind::Spread { .. }));
        let mark = self.temp_mark();
        let base = if self.last_scratch_matches(dst) {
            self.alloc_temps(argc, span)?;
            dst
        } else {
            self.alloc_temps(1 + argc, span)?
        };
        let result = self.emit_new_window(base, argc, callee, &arg_ids, has_spread, span);
        if result.is_ok() && base != dst {
            self.emit_mov(dst, base, span);
        }
        self.free_temps(mark);
        result
    }

    fn emit_new_window(
        &mut self,
        base: u8,
        argc: u16,
        callee: ExprId,
        args: &[ExprId],
        has_spread: bool,
        span: Span,
    ) -> Result<(), JsError> {
        self.compile_expr_to(callee, base)?;
        for (index, &arg) in args.iter().enumerate() {
            if let ExprKind::Spread { arg: inner } = self.arena.expr(arg).kind {
                self.compile_expr_to(inner, base + 1 + index as u8)?;
            } else {
                self.compile_expr_to(arg, base + 1 + index as u8)?;
            }
        }
        if has_spread {
            let payload = (base + 1) as u32 | ((argc as u32) << 8);
            self.emit_ext(ExtOp::ConstructSpread, base as u16, payload, span);
        } else {
            self.emit_abc(Opcode::Construct, base, argc as u8, 0, span);
        }
        Ok(())
    }
}

impl<'a> Compiler<'a> {
    /// Compiles a function expression into `dst` via `NewClosure`.
    pub(crate) fn compile_closure_into(
        &mut self,
        fn_id: FnId,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        self.compile_closure_flags(fn_id, dst, 0, span)
    }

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
        self.emit_ext(ExtOp::NewClosure, dst as u16, child_idx as u32, span);
        Ok(())
    }

    pub(crate) fn compile_child_function(
        &mut self,
        fn_id: FnId,
        parent: usize,
        extra_flags: u16,
    ) -> Result<ChunkId, JsError> {
        let result = self.compile_function_chunk(fn_id, parent, extra_flags);
        if result.is_err() {
            self.funcs.truncate(parent + 1);
            self.cur = parent;
        }
        result
    }

    pub(crate) fn compile_child_empty_constructor(
        &mut self,
        parent: usize,
        derived: bool,
        span: Span,
    ) -> Result<ChunkId, JsError> {
        let result = self.compile_empty_constructor(parent, derived, span);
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
        let func = &self.arena.functions[fn_id.0 as usize];
        let name = func.name.unwrap_or(Atom::INVALID);
        let params_range = func.params;
        let body_range = func.body;
        let expr_body = func.expr_body;
        let parent_strict = self.funcs[parent].strict;
        let strict = func.strict || parent_strict;
        let is_arrow = func.is_arrow;
        let is_async = func.is_async;
        let is_generator = func.is_generator;
        let span = func.span;
        let param_pats = self.arena.pat_items(params_range).to_vec();
        let body_stmts = self.arena.stmt_items(body_range).to_vec();
        self.push_func(Some(parent), strict, is_arrow, name);
        self.ctx_mut().source_span = span;
        let mut flags = extra_flags;
        if strict {
            flags |= ChunkFlags::STRICT;
        }
        if is_arrow {
            flags |= ChunkFlags::ARROW;
        }
        if is_generator {
            flags |= ChunkFlags::GENERATOR;
        }
        if is_async {
            flags |= ChunkFlags::ASYNC;
        }
        let scope_idx = self.push_scope_frame(0);
        self.ctx_mut().func_scope = scope_idx;
        if !is_arrow {
            self.bind_local(self.atom_this, BindingKind::Param, 0, 0, false, false)?;
        }
        let param_count = param_pats.len() as u16;
        if param_count > 254 {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "too many function parameters",
            ));
        }
        self.ctx_mut().param_count = param_count;
        let mut plans = Vec::with_capacity(param_pats.len());
        for &pat_id in &param_pats {
            let slot = self.alloc_hidden_local(span)?;
            plans.push(ParamPlan {
                slot,
                pat: pat_id,
                kind: ParamKind::Simple,
            });
        }
        for (index, plan) in plans.iter_mut().enumerate() {
            let pat = plan.pat;
            let node = self.arena.pat(pat);
            match &node.kind {
                PatKind::Ident(atom) => {
                    plan.kind = ParamKind::Simple;
                    self.bind_local(*atom, BindingKind::Param, plan.slot, 0, false, false)?;
                }
                PatKind::Rest(inner) => {
                    plan.kind = ParamKind::Rest(index as u16);
                    let inner = *inner;
                    if let PatKind::Ident(atom) = self.arena.pat(inner).kind {
                        self.bind_local(atom, BindingKind::Param, plan.slot, 0, false, false)?;
                    } else {
                        self.bind_pattern_names_param(inner, span)?;
                    }
                }
                PatKind::Default { pat: inner, init } => {
                    plan.kind = ParamKind::Default(*init);
                    let inner = *inner;
                    if let PatKind::Ident(atom) = self.arena.pat(inner).kind {
                        self.bind_local(atom, BindingKind::Param, plan.slot, 0, false, false)?;
                    } else {
                        self.bind_pattern_names_param(inner, span)?;
                    }
                }
                _ => {
                    plan.kind = ParamKind::Destructure;
                    self.bind_pattern_names_param(pat, span)?;
                }
            }
        }
        let sloppy = !strict;
        let hoisted = collect_function_vars(self.arena, &body_stmts, sloppy);
        for (atom, kind) in hoisted {
            if self.local_binding(atom).is_some() {
                continue;
            }
            let reg = self.alloc_hidden_local(span)?;
            self.bind_local(atom, kind, reg, 0, false, false)?;
        }
        let mut resets = Vec::new();
        let lexicals = collect_block_lexicals(self.arena, &body_stmts);
        for decl in lexicals {
            if decl.kind == BindingKind::Function {
                continue;
            }
            if self.local_binding(decl.atom).is_some() {
                continue;
            }
            let needs_tdz = first_ref_before(self.arena, &body_stmts, decl.atom, decl.init_pos);
            let reg = self.alloc_hidden_local(span)?;
            self.bind_local(decl.atom, decl.kind, reg, decl.init_pos, needs_tdz, false)?;
            if needs_tdz {
                resets.push(reg);
            }
        }
        if !is_arrow && body_has_dynamic_env(self.arena, &body_stmts, self.atom_eval) {
            flags |= ChunkFlags::HAS_DYNAMIC_ENV;
        }
        let uses_arguments = !is_arrow
            && (mentions_atom(self.arena, &body_stmts, self.atom_arguments)
                || (!expr_body.is_none()
                    && crate::compiler::scope::expr_mentions(
                        self.arena,
                        expr_body,
                        self.atom_arguments,
                    )));
        let mut arguments_reg = None;
        if uses_arguments && self.local_binding(self.atom_arguments).is_none() {
            let reg = self.alloc_hidden_local(span)?;
            self.bind_local(
                self.atom_arguments,
                BindingKind::Arguments,
                reg,
                0,
                false,
                false,
            )?;
            arguments_reg = Some(reg);
            flags |= ChunkFlags::NEEDS_ARGUMENTS;
        }
        self.ctx_mut().flags = flags;
        for reg in resets {
            self.emit_load_prim(PrimKind::Empty, reg, span);
        }
        let func_atom_names: Vec<Atom> = body_stmts
            .iter()
            .filter_map(|&stmt| {
                if let StmtKind::FunctionDecl { func } = &self.arena.stmt(stmt).kind {
                    return self.arena.functions[func.0 as usize].name;
                }
                None
            })
            .collect();
        for atom in func_atom_names {
            self.emit_hoisted_function(atom, span)?;
        }
        if let Some(reg) = arguments_reg {
            self.emit_ext(ExtOp::CreateArguments, reg as u16, 0, span);
        }
        self.emit_params_prologue(&plans, span)?;
        if !expr_body.is_none() {
            let mark = self.temp_mark();
            let dst = self.alloc_temp(span)?;
            self.compile_expr_to(expr_body, dst)?;
            self.emit_abx(Opcode::Return, dst, 0, span);
            self.free_temps(mark);
        } else {
            self.compile_statements(&body_stmts)?;
            let mark = self.temp_mark();
            let dst = self.alloc_temp(span)?;
            self.emit_undefined(dst, span);
            self.emit_abx(Opcode::Return, dst, 0, span);
            self.free_temps(mark);
        }
        self.finalize_current()
    }

    /// Builds a minimal constructor chunk for classes without an explicit ctor.
    pub(crate) fn compile_empty_constructor(
        &mut self,
        parent: usize,
        derived: bool,
        span: Span,
    ) -> Result<ChunkId, JsError> {
        self.push_func(
            Some(parent),
            self.funcs[parent].strict,
            false,
            Atom::INVALID,
        );
        self.ctx_mut().source_span = span;
        let mut flags = if derived {
            ChunkFlags::DERIVED_CTOR
        } else {
            ChunkFlags::CONSTRUCTOR
        };
        if self.funcs[parent].strict {
            flags |= ChunkFlags::STRICT;
        }
        self.ctx_mut().flags = flags;
        let scope_idx = self.push_scope_frame(0);
        self.ctx_mut().func_scope = scope_idx;
        self.bind_local(self.atom_this, BindingKind::Param, 0, 0, false, false)?;
        let mark = self.temp_mark();
        let dst = self.alloc_temp(span)?;
        self.emit_undefined(dst, span);
        self.emit_abx(Opcode::Return, dst, 0, span);
        self.free_temps(mark);
        self.finalize_current()
    }

    fn bind_pattern_names_param(&mut self, pat: PatId, span: Span) -> Result<(), JsError> {
        let mut names = Vec::new();
        pattern_names(self.arena, pat, &mut names);
        for (atom, _) in names {
            if self.local_binding(atom).is_some() {
                continue;
            }
            let reg = self.alloc_hidden_local(span)?;
            self.bind_local(atom, BindingKind::Param, reg, 0, false, false)?;
        }
        Ok(())
    }

    fn emit_hoisted_function(&mut self, atom: Atom, span: Span) -> Result<(), JsError> {
        let node = self.arena.stmts.iter().find_map(|stmt| {
            if let StmtKind::FunctionDecl { func } = &stmt.kind {
                let f = &self.arena.functions[func.0 as usize];
                if f.name == Some(atom) {
                    return Some(*func);
                }
            }
            None
        });
        let Some(func_id) = node else {
            return Ok(());
        };
        let mark = self.temp_mark();
        let tmp = self.alloc_temp(span)?;
        self.compile_closure_into(func_id, tmp, span)?;
        match self.resolve_name(atom)? {
            crate::compiler::scope::Resolved::Local { reg, .. } => self.emit_mov(reg, tmp, span),
            crate::compiler::scope::Resolved::Global => {
                let idx = self.chunk_atom_idx(atom)?;
                self.emit_ext(ExtOp::SetGlobalIc, tmp as u16, idx as u32, span);
            }
            _ => {}
        }
        self.free_temps(mark);
        Ok(())
    }

    fn emit_params_prologue(&mut self, plans: &[ParamPlan], span: Span) -> Result<(), JsError> {
        for plan in plans {
            match plan.kind {
                ParamKind::Simple => {}
                ParamKind::Default(init) => {
                    self.emit_param_default(plan.pat, init, plan.slot, span)?
                }
                ParamKind::Rest(leading) => {
                    self.emit_ext(ExtOp::RestParams, plan.slot as u16, leading as u32, span);
                    let inner = match self.arena.pat(plan.pat).kind {
                        PatKind::Rest(inner) => inner,
                        _ => PatId::NONE,
                    };
                    if !self.param_uses_slot(inner) && !inner.is_none() {
                        self.bind_pattern_from_reg(inner, plan.slot, span)?;
                    }
                }
                ParamKind::Destructure => self.bind_pattern_from_reg(plan.pat, plan.slot, span)?,
            }
        }
        Ok(())
    }

    fn emit_param_default(
        &mut self,
        pat: PatId,
        init: ExprId,
        slot: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let skip = self.new_label();
        let mark = self.temp_mark();
        let cmp = self.alloc_temp(span)?;
        self.emit_load_prim(PrimKind::Undefined, cmp, span);
        self.emit_abc(Opcode::StrictEq, cmp, slot, cmp, span);
        self.emit_jmp_if_false_label(cmp, skip, span);
        self.compile_expr_to(init, slot)?;
        self.bind_label(skip);
        self.free_temps(mark);
        let inner = match self.arena.pat(pat).kind {
            PatKind::Default { pat: inner, .. } => inner,
            _ => pat,
        };
        if !self.param_uses_slot(inner) && !inner.is_none() {
            self.bind_pattern_from_reg(inner, slot, span)?;
        }
        Ok(())
    }

    fn param_uses_slot(&self, pat: PatId) -> bool {
        matches!(self.arena.pat(pat).kind, PatKind::Ident(_))
    }

    /// Compiles the root script or module chunk.
    pub(crate) fn compile_root(
        &mut self,
        program: &Program,
        is_module: bool,
        strict: bool,
    ) -> Result<ChunkId, JsError> {
        let name = self
            .atoms
            .intern(if is_module { "module" } else { "script" });
        let strict_flag = strict || program.strict;
        self.push_func(None, strict_flag, false, name);
        self.ctx_mut().source_span = Span::new(0, u32::MAX);
        let mut flags = 0u16;
        if strict_flag {
            flags |= ChunkFlags::STRICT;
        }
        self.ctx_mut().flags = flags;
        let scope_idx = self.push_scope_frame(0);
        self.ctx_mut().func_scope = scope_idx;
        self.bind_local(self.atom_this, BindingKind::Param, 0, 0, false, false)?;
        if is_module {
            self.compile_module_root(program)?;
        } else {
            self.compile_script_root(program)?;
        }
        self.finalize_current()
    }

    fn compile_script_root(&mut self, program: &Program) -> Result<(), JsError> {
        let stmts = program.statements().to_vec();
        let span = Span::new(0, 0);
        let sloppy = !self.ctx().strict;
        let hoisted = collect_function_vars(self.arena, &stmts, sloppy);
        for (atom, kind) in hoisted {
            if self.local_binding(atom).is_some() {
                continue;
            }
            self.bind_local(atom, kind, 0, 0, false, true)?;
            let idx = self.chunk_atom_idx(atom)?;
            self.emit_ext(ExtOp::DeclareGlobalVar, 0, idx as u32, span);
        }
        let lexicals = collect_block_lexicals(self.arena, &stmts);
        for decl in lexicals {
            if decl.kind == BindingKind::Function || self.local_binding(decl.atom).is_some() {
                continue;
            }
            self.bind_local(decl.atom, decl.kind, 0, decl.init_pos, false, true)?;
            let idx = self.chunk_atom_idx(decl.atom)?;
            self.emit_ext(ExtOp::DeclareGlobalLex, 0, idx as u32, span);
        }
        let mut func_names = Vec::new();
        for &stmt in &stmts {
            if let StmtKind::FunctionDecl { func } = &self.arena.stmt(stmt).kind {
                let node = &self.arena.functions[func.0 as usize];
                if let Some(atom) = node.name
                    && !func_names.contains(&atom)
                {
                    func_names.push(atom);
                }
            }
        }
        for atom in func_names {
            self.emit_hoisted_global_function(atom, span)?;
        }
        let count = stmts.len();
        for (index, &stmt_id) in stmts.iter().enumerate() {
            if index + 1 == count
                && let StmtKind::Expr { expr } = self.arena.stmt(stmt_id).kind
            {
                let mark = self.temp_mark();
                let dst = self.alloc_temp(self.arena.stmt(stmt_id).span)?;
                self.compile_expr_to(expr, dst)?;
                self.emit_abx(Opcode::Return, dst, 0, self.arena.stmt(stmt_id).span);
                self.free_temps(mark);
                return Ok(());
            }
            self.compile_stmt(stmt_id)?;
        }
        let mark = self.temp_mark();
        let dst = self.alloc_temp(span)?;
        self.emit_undefined(dst, span);
        self.emit_abx(Opcode::Return, dst, 0, span);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_hoisted_global_function(&mut self, atom: Atom, span: Span) -> Result<(), JsError> {
        let func_id = self.arena.stmts.iter().find_map(|stmt| {
            if let StmtKind::FunctionDecl { func } = &stmt.kind {
                let f = &self.arena.functions[func.0 as usize];
                if f.name == Some(atom) {
                    return Some(*func);
                }
            }
            None
        });
        let Some(func_id) = func_id else {
            return Ok(());
        };
        let mark = self.temp_mark();
        let tmp = self.alloc_temp(span)?;
        self.compile_closure_into(func_id, tmp, span)?;
        let idx = self.chunk_atom_idx(atom)?;
        self.emit_ext(ExtOp::SetGlobalIc, tmp as u16, idx as u32, span);
        self.free_temps(mark);
        Ok(())
    }
}
