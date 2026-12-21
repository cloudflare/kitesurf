// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Function, arrow, method, and root chunk compilation.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::scope::{
    analyze_lexicals, collect_block_lexicals, collect_function_vars, BindingKind,
};
use smallvec::SmallVec;
use crate::parser::PError as JsError;
use crate::error::{ErrorKind, Span};
use crate::parser::ast::*;
use crate::value::ChunkId;

#[path = "direct_eval.rs"]
mod direct_eval;

#[path = "func_params.rs"]
mod func_params;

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
            !alternate.is_none()
                && stmt_terminates(arena, *consequent)
                && stmt_terminates(arena, *alternate)
        }
        _ => false,
    }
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

    fn prepare_window_base(&mut self, dst: u8, after: u16, span: Span) -> Result<u8, JsError> {
        let temp_start = self.ctx().locals_next + self.ctx().temp_live;
        if u16::from(dst) + 1 == temp_start {
            self.alloc_temps(after, span)?;
            return Ok(dst);
        }
        self.alloc_temps(1 + after, span)
    }

    fn fill_method_window(
        &mut self,
        base: u8,
        callee: ExprId,
        args: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        let arg_ids = arena.expr_items(args);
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
        let slot = self.reusable_ic_slot(atom);
        let has_spread = arg_ids
            .iter()
            .any(|id| matches!(self.arena.expr(*id).kind, ExprKind::Spread { .. }));
        if has_spread {
            if let Some(slot) = slot {
                self.emit_abc(Opcode::GetPropIc, base, base + 1, slot, span);
            } else {
                let mark = self.temp_mark();
                let key = self.alloc_temp(span)?;
                self.emit_atom_key_const(atom, key, span)?;
                self.emit_abc(Opcode::GetElem, base, base + 1, key, span);
                self.free_temps(mark);
            }
        } else if slot.is_none() {
            let mark = self.temp_mark();
            let key = self.alloc_temp(span)?;
            self.emit_atom_key_const(atom, key, span)?;
            self.emit_abc(Opcode::GetElem, base, base + 1, key, span);
            self.free_temps(mark);
        }
        for (index, &arg) in arg_ids.iter().enumerate() {
            let reg = base + 2 + index as u8;
            if let ExprKind::Spread { arg: inner } = self.arena.expr(arg).kind {
                self.compile_expr_to(inner, reg)?;
            } else {
                self.compile_expr_to(arg, reg)?;
                if has_spread {
                    self.wrap_spread_argument(reg, span);
                }
            }
        }
        if has_spread {
            let payload = (base + 2) as u32 | ((argc as u32) << 8);
            self.emit_ext(ExtOp::CallSpread, base as u16, payload, span);
            return Ok(());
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
        let arena = self.arena;
        let arg_ids = arena.expr_items(args);
        if arg_ids
            .iter()
            .any(|id| matches!(arena.expr(*id).kind, ExprKind::Spread { .. }))
        {
            return self.emit_spread_call_into(dst, callee, arg_ids, span);
        }
        if self.is_method_call(callee) {
            let mark = self.temp_mark();
            let argc = arg_ids.len() as u16;
            let base = self.prepare_window_base(dst, 1 + argc, span)?;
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
        let argc = arg_ids.len() as u16;
        let mark = self.temp_mark();
        let base = self.prepare_window_base(dst, 1 + argc, span)?;
        let result = self.emit_plain_call_window(base, argc, callee, arg_ids, span);
        if result.is_ok() && base != dst {
            self.emit_mov(dst, base, span);
        }
        self.free_temps(mark);
        result
    }

    fn emit_spread_call_into(
        &mut self,
        dst: u8,
        callee: ExprId,
        arg_ids: &[ExprId],
        span: Span,
    ) -> Result<(), JsError> {
        let argc = arg_ids.len() as u16;
        let mark = self.temp_mark();
        let base = self.prepare_window_base(dst, 1 + argc, span)?;
        let node = self.arena.expr(callee);
        let cspan = node.span;
        if let ExprKind::Member {
            object,
            property,
            optional: false,
        } = node.kind
            && !matches!(self.arena.expr(object).kind, ExprKind::Super)
        {
            self.compile_expr_to(object, base + 1)?;
            match property {
                MemberProp::Ident(atom) => {
                    if let Some(slot) = self.reusable_ic_slot(atom) {
                        self.emit_abc(Opcode::GetPropIc, base, base + 1, slot, cspan);
                    } else {
                        let inner = self.temp_mark();
                        let key = self.alloc_temp(cspan)?;
                        self.emit_atom_key_const(atom, key, cspan)?;
                        self.emit_abc(Opcode::GetElem, base, base + 1, key, cspan);
                        self.free_temps(inner);
                    }
                }
                MemberProp::Expr(key_expr) => {
                    let inner = self.temp_mark();
                    let key = self.alloc_temp(cspan)?;
                    self.compile_expr_to(key_expr, key)?;
                    self.emit_abc(Opcode::GetElem, base, base + 1, key, cspan);
                    self.free_temps(inner);
                }
                MemberProp::Private(atom) => {
                    let idx = self.chunk_atom_idx(atom)?;
                    let payload = (base + 1) as u32 | ((idx as u32) << 8);
                    self.emit_ext(ExtOp::GetPrivate, base as u16, payload, cspan);
                }
            }
        } else {
            self.compile_expr_to(callee, base)?;
            self.emit_undefined(base + 1, span);
        }
        for (index, &arg) in arg_ids.iter().enumerate() {
            let reg = base + 2 + index as u8;
            if let ExprKind::Spread { arg: inner } = self.arena.expr(arg).kind {
                self.compile_expr_to(inner, reg)?;
            } else {
                self.compile_expr_to(arg, reg)?;
                self.wrap_spread_argument(reg, span);
            }
        }
        let payload = (base + 2) as u32 | ((argc as u32) << 8);
        self.emit_ext(ExtOp::CallSpread, base as u16, payload, span);
        if base != dst {
            self.emit_mov(dst, base, span);
        }
        self.free_temps(mark);
        Ok(())
    }

    fn emit_plain_call_window(
        &mut self,
        base: u8,
        argc: u16,
        callee: ExprId,
        arg_ids: &[ExprId],
        span: Span,
    ) -> Result<(), JsError> {
        let is_direct_eval = self.is_direct_eval_callee(callee);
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

    fn is_direct_eval_callee(&self, mut callee: ExprId) -> bool {
        while let ExprKind::Paren { inner } = self.arena.expr(callee).kind {
            callee = inner;
        }
        matches!(
            self.arena.expr(callee).kind,
            ExprKind::Identifier(atom) if atom == self.atom_eval
        )
    }

    fn emit_super_call(&mut self, dst: u8, args: Range, span: Span) -> Result<(), JsError> {
        let arena = self.arena;
        let arg_ids = arena.expr_items(args);
        let argc = arg_ids.len() as u16;
        let mark = self.temp_mark();
        if self.args_have_spread(args) {
            self.emit_super_spread_call(dst, args, span)?;
        } else {
            let base = self.alloc_temps(argc.max(1), span)?;
            for (index, &arg) in arg_ids.iter().enumerate() {
                self.compile_expr_to(arg, base + index as u8)?;
            }
            let payload = base as u32 | ((argc as u32) << 8);
            self.emit_ext(ExtOp::SuperConstruct, dst as u16, payload, span);
        }
        if self.ctx().flags & ChunkFlags::DERIVED_CTOR != 0
            && !self.pending_instance_fields.is_empty()
        {
            let fields = std::mem::take(&mut self.pending_instance_fields);
            self.emit_instance_fields(&fields, span)?;
        }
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
        let arena = self.arena;
        let arg_ids = arena.expr_items(args);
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
        let arena = self.arena;
        let arg_ids = arena.expr_items(args);
        let argc = arg_ids.len() as u16;
        let has_spread = arg_ids
            .iter()
            .any(|id| matches!(arena.expr(*id).kind, ExprKind::Spread { .. }));
        let mark = self.temp_mark();
        let base = self.prepare_window_base(dst, argc, span)?;
        let result = self.emit_new_window(base, argc, callee, arg_ids, has_spread, span);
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
            let reg = base + 1 + index as u8;
            if let ExprKind::Spread { arg: inner } = self.arena.expr(arg).kind {
                self.compile_expr_to(inner, reg)?;
            } else {
                self.compile_expr_to(arg, reg)?;
                if has_spread {
                    self.wrap_spread_argument(reg, span);
                }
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
            self.bind_local(name, BindingKind::Const, reg, 0, false, false)?;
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
        let arena = self.arena;
        let func = &arena.functions[fn_id.0 as usize];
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
        let func_mentions_arguments = func.mentions_arguments;
        let func_has_dynamic_env = func.has_dynamic_env;
        let func_has_var = func.has_var;
        let param_pats = arena.pat_items(params_range);
        let body_stmts = arena.stmt_items(body_range);
        self.push_func(Some(parent), strict, is_arrow, name);
        self.ctx_mut().source_span = span;
        if !body_stmts.is_empty() || !expr_body.is_none() {
            self.reserve_shared_ic_slots();
        }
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
        // Eval only sees bindings recorded in the caller's frame. An arrow's
        // receiver comes from its enclosing scope, not the call site's register zero.
        if is_arrow && func_has_dynamic_env {
            self.emit_this(0, span)?;
        }
        if !is_arrow || func_has_dynamic_env {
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
        let mut plans: SmallVec<[ParamPlan; 8]> = SmallVec::with_capacity(param_pats.len());
        for &pat_id in param_pats {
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
                    self.bind_param_name(*atom, plan.slot)?;
                }
                PatKind::Rest(inner) => {
                    plan.kind = ParamKind::Rest(index as u16);
                    let inner = *inner;
                    if let PatKind::Ident(atom) = self.arena.pat(inner).kind {
                        self.bind_param_name(atom, plan.slot)?;
                    } else {
                        self.bind_pattern_names_param(inner, span)?;
                    }
                }
                PatKind::Default { pat: inner, init } => {
                    plan.kind = ParamKind::Default(*init);
                    let inner = *inner;
                    if let PatKind::Ident(atom) = self.arena.pat(inner).kind {
                        self.bind_param_name(atom, plan.slot)?;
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
        for plan in &plans {
            if let ParamKind::Rest(leading) = plan.kind {
                self.emit_ext(ExtOp::RestParams, plan.slot as u16, leading as u32, span);
            }
        }
        let separate = Self::has_parameter_expressions(&plans);
        let sloppy = !strict;
        let hoisted: SmallVec<[(Atom, BindingKind); 8]> = if func_has_var {
            collect_function_vars(arena, body_stmts, sloppy)
        } else {
            SmallVec::new()
        };
        let mut resets: SmallVec<[(u8, Option<u16>); 4]> = SmallVec::new();
        let mut lexicals = collect_block_lexicals(arena, body_stmts);
        analyze_lexicals(arena, body_stmts, &mut lexicals);
        if !is_arrow && func_has_dynamic_env {
            flags |= ChunkFlags::HAS_DYNAMIC_ENV;
        }
        let uses_arguments = !is_arrow && (func_mentions_arguments || func_has_dynamic_env);
        if separate {
            let mut arguments_reg = None;
            if (uses_arguments || (is_arrow && func_has_dynamic_env))
                && self.local_binding(self.atom_arguments).is_none()
            {
                let reg = self.alloc_hidden_local(span)?;
                self.bind_local(
                    self.atom_arguments,
                    BindingKind::Arguments,
                    reg,
                    0,
                    false,
                    false,
                )?;
                if !is_arrow {
                    arguments_reg = Some(reg);
                    flags |= ChunkFlags::NEEDS_ARGUMENTS;
                }
            }
            self.ctx_mut().flags = flags;
            if let Some(reg) = arguments_reg {
                self.emit_ext(ExtOp::CreateArguments, reg as u16, 0, span);
            }
            self.emit_params_prologue(&plans, span)?;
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
            for (atom, kind) in hoisted {
                if self.local_binding(atom).is_some() {
                    continue;
                }
                let (reg, wide) = self.alloc_local_slot(span)?;
                self.bind_local_slot(atom, kind, reg, wide, 0, false, false)?;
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
            let mut arguments_reg = None;
            if (uses_arguments || (is_arrow && func_has_dynamic_env))
                && self.local_binding(self.atom_arguments).is_none()
            {
                let reg = self.alloc_hidden_local(span)?;
                self.bind_local(
                    self.atom_arguments,
                    BindingKind::Arguments,
                    reg,
                    0,
                    false,
                    false,
                )?;
                if !is_arrow {
                    arguments_reg = Some(reg);
                    flags |= ChunkFlags::NEEDS_ARGUMENTS;
                }
            }
            self.ctx_mut().flags = flags;
            for &(reg, wide) in resets.iter() {
                self.emit_reset_local(reg, wide, span)?;
            }
            if let Some(reg) = arguments_reg {
                self.emit_ext(ExtOp::CreateArguments, reg as u16, 0, span);
            }
            self.emit_params_prologue(&plans, span)?;
        }
        let mut func_decls: SmallVec<[(Atom, FnId); 4]> = SmallVec::new();
        if func_has_var {
            for &stmt in body_stmts {
                if let StmtKind::FunctionDecl { func } = &arena.stmt(stmt).kind
                    && let Some(atom) = arena.functions[func.0 as usize].name
                {
                    func_decls.push((atom, *func));
                }
            }
        }
        for (atom, func_id) in func_decls {
            self.emit_hoisted_function(atom, func_id, span)?;
        }
        let param_end = self.ctx().code.len() as u32;
        if self.ctx().flags & ChunkFlags::CONSTRUCTOR != 0
            && !self.pending_instance_fields.is_empty()
        {
            let fields = std::mem::take(&mut self.pending_instance_fields);
            self.emit_instance_fields(&fields, span)?;
        }
        if !expr_body.is_none() {
            let mark = self.temp_mark();
            if let Some(reg) = self.try_direct_local(expr_body)? {
                self.emit_abx(Opcode::Return, reg, 0, span);
            } else {
                let dst = self.alloc_temp(span)?;
                self.compile_expr_to(expr_body, dst)?;
                self.emit_abx(Opcode::Return, dst, 0, span);
            }
            self.free_temps(mark);
        } else {
            self.compile_statements(body_stmts)?;
            if !body_stmts
                .last()
                .is_some_and(|&stmt| stmt_terminates(arena, stmt))
            {
                let mark = self.temp_mark();
                let dst = self.alloc_temp(span)?;
                self.emit_undefined(dst, span);
                self.emit_abx(Opcode::Return, dst, 0, span);
                self.free_temps(mark);
            }
        }
        if func_has_dynamic_env {
            let kind = if is_arrow { "arrow" } else { "fn" };
            self.record_eval_scope(kind, param_end);
        }
        self.finalize_current()
    }

    /// Builds a minimal constructor chunk for classes without an explicit ctor.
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
        match self.resolve_name(atom)? {
            crate::compiler::scope::Resolved::Local { reg, .. } => self.emit_mov(reg, tmp, span),
            crate::compiler::scope::Resolved::WideLocal { slot, .. } => {
                self.emit_set_wide_local(tmp, slot, span);
            }
            crate::compiler::scope::Resolved::Upval { index, .. } => {
                self.emit_abx(Opcode::SetUpval, tmp, index, span);
            }
            crate::compiler::scope::Resolved::Global => {
                let idx = self.chunk_atom_idx(atom)?;
                self.emit_ext(ExtOp::SetGlobalIc, tmp as u16, idx as u32, span);
            }
        }
        self.free_temps(mark);
        Ok(())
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
        if is_module {
            self.compile_module_root(program)?;
        } else {
            self.compile_script_root(program)?;
            self.record_eval_scope("script", 0);
        }
        self.finalize_current()
    }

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
            self.emit_ext(ExtOp::DeclareGlobalVar, 0, idx as u32, span);
        }
        let lexicals = collect_block_lexicals(arena, stmts);
        for decl in lexicals {
            if decl.kind == BindingKind::Function || self.local_binding(decl.atom).is_some() {
                continue;
            }
            self.bind_local(decl.atom, decl.kind, 0, decl.init_pos, false, true)?;
            let idx = self.chunk_atom_idx(decl.atom)?;
            self.emit_ext(ExtOp::DeclareGlobalLex, 0, idx as u32, span);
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
        let count = stmts.len();
        for (index, &stmt_id) in stmts.iter().enumerate() {
            if index + 1 == count
                && let StmtKind::Expr { expr } = arena.stmt(stmt_id).kind
            {
                let mark = self.temp_mark();
                let dst = self.alloc_temp(arena.stmt(stmt_id).span)?;
                self.compile_expr_to(expr, dst)?;
                self.emit_abx(Opcode::Return, dst, 0, arena.stmt(stmt_id).span);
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

    fn record_eval_scope(&mut self, kind: &str, param_end: u32) {
        let cur = self.cur;
        let mut text = format!("\u{1}ks-eval-scope|{kind}|{param_end}|");
        let mut first = true;
        let bindings = self
            .funcs
            .get(cur)
            .into_iter()
            .flat_map(|func| func.scopes.iter().rev())
            .flat_map(|frame| frame.bindings.iter());
        for binding in bindings {
            if binding.global {
                continue;
            }
            let Some(name) = self.atoms.resolve(binding.atom) else {
                continue;
            };
            let tag = match binding.kind {
                BindingKind::Var => 'v',
                BindingKind::Function => 'f',
                BindingKind::Param => 'p',
                BindingKind::Arguments => 'a',
                BindingKind::Catch => 'c',
                BindingKind::Let | BindingKind::Const | BindingKind::Class => 'l',
            };
            if !first {
                text.push(';');
            }
            first = false;
            let slot = binding.wide_slot.map_or(u32::from(binding.reg), u32::from);
            text.push_str(&format!("{name}={slot}={tag}"));
        }
        let id = self.heap.strings.intern_str(&text);
        let value = crate::value::Value::from_string(id);
        self.ctx_mut().consts.push(value);
    }
}
