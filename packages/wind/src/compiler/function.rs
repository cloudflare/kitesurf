// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Function, arrow, method, and root chunk compilation.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::dynamic_scope::DynamicScope;
use crate::compiler::emit::{Compiler, MAX_FAST_LOCAL};
use crate::compiler::module::ModulePart;
use crate::compiler::scope::{
    analyze_lexicals, collect_block_lexicals, collect_function_vars, BindingKind,
};
use smallvec::SmallVec;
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
        let arg_ids = self.arena.expr_items(args);
        if let Some(list) = self.applied_arguments(callee, arg_ids) {
            let base = self.alloc_temp(span)?;
            self.emit_apply_arguments(base, list, callee, arg_ids[0], span)?;
            return Ok(base);
        }
        let argc = arg_ids.len() as u16;
        let has_spread = arg_ids
            .iter()
            .any(|id| matches!(self.arena.expr(*id).kind, ExprKind::Spread { .. }));
        if !self.temps_fit(2 + argc) {
            return self.emit_large_method_call(0, callee, arg_ids, false, span);
        }
        if has_spread {
            let base = self.alloc_temps(2 + argc, span)?;
            self.fill_method_window(base, callee, args, span)?;
            return Ok(base);
        }
        let base = self.alloc_temp(span)?;
        self.fill_method_two_phase(base, callee, arg_ids, span)?;
        Ok(base)
    }

    fn prepare_call_base(&mut self, dst: u8, span: Span) -> Result<u8, JsError> {
        let temp_start = self.ctx().locals_next + self.ctx().temp_live;
        if u16::from(dst) + 1 == temp_start {
            return Ok(dst);
        }
        self.alloc_temp(span)
    }

    fn fill_method_two_phase(
        &mut self,
        base: u8,
        callee: ExprId,
        arg_ids: &[ExprId],
        span: Span,
    ) -> Result<(), JsError> {
        let ExprKind::Member {
            object, property, ..
        } = self.arena.expr(callee).kind
        else {
            return Err(JsError::new(ErrorKind::InternalError, "not a method call"));
        };
        let MemberProp::Ident(atom) = property else {
            return Err(JsError::new(ErrorKind::InternalError, "not a method call"));
        };
        let receiver = self.alloc_temps(1, span)?;
        debug_assert_eq!(receiver, base + 1);
        self.compile_expr_to(object, base + 1)?;
        let slot = self.reusable_ic_slot(atom);
        if slot.is_none() {
            let mark = self.temp_mark();
            let key = self.alloc_temp(span)?;
            self.emit_atom_key_const(atom, key, span)?;
            self.emit_abc(Opcode::GetElem, base, base + 1, key, span);
            self.free_temps(mark);
        }
        let slot = self.load_method_before(base, slot, arg_ids, span)?;
        let argc = arg_ids.len() as u16;
        for (offset, &arg) in arg_ids.iter().enumerate() {
            let reg = self.alloc_temp(span)?;
            debug_assert_eq!(u16::from(reg), u16::from(base) + 2 + offset as u16);
            self.compile_expr_to(arg, reg)?;
        }
        match slot {
            Some(slot) => self.emit_abc(Opcode::CallMethodIc, base, argc as u8, slot, span),
            None => self.emit_abc(Opcode::Call, base, argc as u8, 0, span),
        }
        Ok(())
    }

    /// Reads the method into `base` when evaluating `args` could run code that replaces it.
    /// Returns the slot only if the call itself can still read the method.
    pub(super) fn load_method_before(
        &mut self,
        base: u8,
        slot: Option<u8>,
        args: &[ExprId],
        span: Span,
    ) -> Result<Option<u8>, JsError> {
        let Some(slot) = slot else {
            return Ok(None);
        };
        for &arg in args {
            if !self.is_inert(arg)? {
                self.emit_abc(Opcode::GetPropIc, base, base + 1, slot, span);
                return Ok(None);
            }
        }
        Ok(Some(slot))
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
        let slot = match has_spread {
            true => None,
            false => self.load_method_before(base, slot, arg_ids, span)?,
        };
        if has_spread && let Some((prefix, rest)) = self.trailing_virtual_rest(arg_ids) {
            return self.emit_rest_spread_call(base, prefix, rest, false, span);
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

    fn is_plain_method_member(&self, callee: ExprId) -> bool {
        if !self.is_method_call(callee) {
            return false;
        }
        matches!(
            self.arena.expr(callee).kind,
            ExprKind::Member {
                property: MemberProp::Ident(_),
                ..
            }
        )
    }

    /// Evaluates a chain of `a.m(...).n(...)` calls iteratively in a fixed window.
    fn try_emit_method_chain(
        &mut self,
        dst: u8,
        callee: ExprId,
        args: Range,
        span: Span,
    ) -> Result<bool, JsError> {
        let mut steps: SmallVec<[(ExprId, Range); 4]> = SmallVec::new();
        let mut method_callee = callee;
        let mut method_args = args;
        let base_expr;
        loop {
            let ExprKind::Member { object, .. } = self.arena.expr(method_callee).kind else {
                return Ok(false);
            };
            let arg_ids = self.arena.expr_items(method_args);
            if arg_ids.len() > 200
                || arg_ids
                    .iter()
                    .any(|id| matches!(self.arena.expr(*id).kind, ExprKind::Spread { .. }))
            {
                return Ok(false);
            }
            steps.push((method_callee, method_args));
            let ExprKind::Call {
                callee: inner_callee,
                args: inner_args,
                optional: false,
            } = self.arena.expr(object).kind
            else {
                base_expr = object;
                break;
            };
            if self.chain_needs_optional(object)
                || self.args_have_spread(inner_args)
                || !self.is_plain_method_member(inner_callee)
                || self
                    .applied_arguments(inner_callee, self.arena.expr_items(inner_args))
                    .is_some()
            {
                base_expr = object;
                break;
            }
            method_callee = inner_callee;
            method_args = inner_args;
        }
        if steps.len() < 2 {
            return Ok(false);
        }
        let mark = self.temp_mark();
        let base_reg = self.prepare_call_base(dst, span)?;
        let receiver = self.alloc_temps(1, span)?;
        debug_assert_eq!(receiver, base_reg + 1);
        let result = (|| {
            self.compile_expr_to(base_expr, base_reg + 1)?;
            let window_mark = self.temp_mark();
            let count = steps.len();
            for (index, &(step_callee, step_args)) in steps.iter().rev().enumerate() {
                let ExprKind::Member {
                    property: MemberProp::Ident(atom),
                    ..
                } = self.arena.expr(step_callee).kind
                else {
                    return Err(JsError::new(ErrorKind::InternalError, "not a method call"));
                };
                let span = self.arena.expr(step_callee).span;
                let slot = self.reusable_ic_slot(atom);
                if slot.is_none() {
                    let key_mark = self.temp_mark();
                    let key = self.alloc_temp(span)?;
                    self.emit_atom_key_const(atom, key, span)?;
                    self.emit_abc(Opcode::GetElem, base_reg, base_reg + 1, key, span);
                    self.free_temps(key_mark);
                }
                let arg_ids = self.arena.expr_items(step_args);
                let slot = self.load_method_before(base_reg, slot, arg_ids, span)?;
                let argc = arg_ids.len() as u16;
                for (offset, &arg) in arg_ids.iter().enumerate() {
                    let reg = self.alloc_temp(span)?;
                    debug_assert_eq!(u16::from(reg), u16::from(base_reg) + 2 + offset as u16);
                    self.compile_expr_to(arg, reg)?;
                }
                match slot {
                    Some(slot) => {
                        self.emit_abc(Opcode::CallMethodIc, base_reg, argc as u8, slot, span)
                    }
                    None => self.emit_abc(Opcode::Call, base_reg, argc as u8, 0, span),
                }
                self.free_temps(window_mark);
                if index + 1 == count {
                    if base_reg != dst {
                        self.emit_mov(dst, base_reg, span);
                    }
                } else {
                    self.emit_mov(base_reg + 1, base_reg, span);
                }
            }
            Ok(())
        })();
        self.free_temps(mark);
        result.map(|_| true)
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
        if !self.window_fits(dst, argc) {
            let base = self.prepare_window_base(dst, 1, span)?;
            self.compile_expr_to(callee, base)?;
            self.emit_argument_array(base + 1, arg_ids, span)?;
            let payload = u32::from(base + 1) | (1u32 << 8) | (1u32 << 16);
            self.emit_ext(ExtOp::ConstructSpread, base as u16, payload, span);
            if base != dst {
                self.emit_mov(dst, base, span);
            }
            self.free_temps(mark);
            return Ok(());
        }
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
        if has_spread && let Some((prefix, rest)) = self.trailing_virtual_rest(args) {
            return self.emit_rest_spread_call(base, prefix, rest, true, span);
        }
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
        let func_has_direct_eval = func.has_direct_eval;
        let stores_new_target = !is_arrow && (func.mentions_new_target || func_has_direct_eval);
        let func_has_var = func.has_var;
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
        let param_count = param_pats.len() as u16;
        let simple_params = param_pats
            .iter()
            .all(|&pat| matches!(arena.pat(pat).kind, PatKind::Ident(_)));
        let spill_params =
            simple_params && param_count > 63 && !func_mentions_arguments && !func_has_direct_eval;
        if param_count > 254 && !spill_params {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "too many function parameters",
            ));
        }
        self.ctx_mut().param_count = param_count;
        let mut plans: SmallVec<[ParamPlan; 8]> = SmallVec::with_capacity(param_pats.len());
        if spill_params {
            if param_count > 254 {
                let start_slot = param_count + 1;
                let f = self.ctx_mut();
                if f.wide_locals_next < start_slot {
                    f.wide_locals_next = start_slot;
                }
            }
            let mut copies: Vec<(u8, u16)> = Vec::new();
            for (index, &pat_id) in param_pats.iter().enumerate() {
                let PatKind::Ident(atom) = self.arena.pat(pat_id).kind else {
                    return Err(JsError::new(
                        ErrorKind::InternalError,
                        "too many function parameters",
                    ));
                };
                if index >= 255 {
                    let slot = (1 + index) as u16;
                    let f = self.ctx_mut();
                    if slot + 1 > f.max_regs {
                        f.max_regs = slot + 1;
                    }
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
        let uses_arguments = !is_arrow && (func_mentions_arguments || func_has_direct_eval);
        let arguments_use = match uses_arguments {
            true => self.arguments_use(fn_id, &plans),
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
        // Extra arguments and old temporaries may still sit in the registers of these variables.
        // Not a SmallVec: nested functions recurse here, so inline space lowers the nesting limit.
        let mut undefined_vars: Vec<(Atom, u8, Option<u16>)> = Vec::new();
        let mut resets: Vec<(u8, Option<u16>)> = Vec::new();
        let mut lexicals = collect_block_lexicals(arena, body_stmts);
        let eval_atom = self.atom_eval;
        analyze_lexicals(arena, body_stmts, &mut lexicals, eval_atom);
        if !is_arrow && func_has_direct_eval {
            flags |= ChunkFlags::HAS_DYNAMIC_ENV;
        }
        if separate {
            let arguments_reg = self.bind_arguments_object(uses_arguments, span)?;
            if arguments_reg.is_some() {
                flags |= ChunkFlags::NEEDS_ARGUMENTS;
            }
            if arguments_reg.is_none() {
                for plan in &plans {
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
            self.emit_params_prologue(&plans, arguments_reg, span)?;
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
                flags |= ChunkFlags::NEEDS_ARGUMENTS;
                self.ctx_mut().kept_arguments = kept_arguments;
                if !strict && !simple_params {
                    arguments_payload = RESTRICTED_CALLEE;
                } else if arguments_use == ArgumentsUse::Mapped && !strict {
                    arguments_payload = self.arguments_map_payload(&plans)?;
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
            self.emit_params_prologue(&plans, arguments_reg, span)?;
        }
        self.emit_undefined_vars(&undefined_vars, func, span)?;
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
        if is_generator {
            let label = self.new_label();
            self.bind_label(label);
            self.ctx_mut().body_label = Some(label);
        }
        if self.ctx().flags & ChunkFlags::CONSTRUCTOR != 0
            && !self.pending_instance_fields.is_empty()
        {
            let fields = std::mem::take(&mut self.pending_instance_fields);
            self.emit_instance_fields(&fields, span)?;
        }
        if checks_uninitialized_this
            && flags & ChunkFlags::DERIVED_CTOR != 0
            && expr_body.is_none()
            && body_stmts
                .first()
                .is_some_and(|&stmt| Self::stmt_is_direct_super_call(arena, stmt))
        {
            self.ctx_mut().prove_this_initialized = true;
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
                || !crate::compiler::bytecode::entry::ends_safely_code(&self.ctx().code)
            {
                self.emit_implicit_return(is_generator, span)?;
            }
        }
        self.finalize_function(params_range)
    }

    fn push_variable_object_scope(&mut self, reg: Option<u8>) {
        let Some(reg) = reg else { return };
        let cur = self.cur;
        self.funcs[cur]
            .dynamic_scopes
            .push(DynamicScope { reg, frame: 0 });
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
