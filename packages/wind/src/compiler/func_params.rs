// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Function parameter binding and parameter/body scope helpers.

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::buffers::PendingChunk;
use crate::compiler::bytecode::{ChunkFlags, ExtOp, Opcode, PrimKind, SCOPE_FROM_CLOSURE};
use crate::compiler::emit::{Compiler, VirtualRest};
use crate::compiler::function::{ParamKind, ParamPlan};
use crate::compiler::module::ModulePart;
use crate::compiler::scope::{
    BindingKind, LexDecls, NameList, TRACKED, analyze_params, collect_block_lexicals,
    collect_function_vars, declare_param_names, early_reads, pattern_names,
};
use crate::error::{ErrorKind, Span};
use crate::parser::PError as JsError;
use crate::parser::ast::{
    ExprId, ExprKind, FnId, FunctionAst, FunctionBody, LazyBits, MemberProp, PatId, PatKind,
    Program, StmtKind,
};
use crate::value::ChunkId;

/// Every call of the function clears these registers, so there should not be many of them.
/// Longer argument lists are rare, and still work with an object.
const KEPT_ARGUMENTS: u16 = 8;

impl<'a> Compiler<'a> {
    /// Returns true when parameters require a separate body environment.
    pub(super) fn has_parameter_expressions(plans: &[ParamPlan]) -> bool {
        plans
            .iter()
            .any(|plan| !matches!(plan.kind, ParamKind::Simple))
    }

    /// Gives an initial value to every variable that something can read before the function has
    /// written it.
    pub(super) fn emit_undefined_vars(
        &mut self,
        vars: &[(Atom, u8, Option<u16>)],
        func: &FunctionAst,
        span: Span,
    ) -> Result<(), JsError> {
        let mut early = u64::MAX;
        if !vars.is_empty()
            && !func.lazy.has(LazyBits::DYNAMIC)
            && let FunctionBody::Stmts { stmts, .. } = func.body(self.arena)
        {
            let names: SmallVec<[Atom; 8]> = vars.iter().map(|&(atom, ..)| atom).collect();
            early = early_reads(self.arena, stmts, &names);
        }
        let needed = |index: usize| index >= TRACKED || early & (1 << index) != 0;
        let last = (0..vars.len()).rfind(|&index| needed(index));
        let first = (0..vars.len()).find(|&index| needed(index));
        let (Some(first), Some(last)) = (first, last) else {
            return Ok(());
        };
        for (index, &(_, reg, wide)) in vars.iter().enumerate().take(last + 1).skip(first) {
            // One instruction fills a row of registers. A variable in the middle that needs no
            // value gets one as well, because leaving it out would take a second instruction.
            if wide.is_none() || needed(index) {
                self.emit_undefined_local(reg, wide, span)?;
            }
        }
        Ok(())
    }

    /// Binds a parameter name; duplicate sloppy parameters share the last slot.
    pub(super) fn bind_param_name(&mut self, atom: Atom, slot: u8) -> Result<(), JsError> {
        self.bind_param_name_slot(atom, slot, None)
    }

    /// Binds a parameter name to a fast or wide slot; duplicate sloppy parameters share the last.
    pub(super) fn bind_param_name_slot(
        &mut self,
        atom: Atom,
        reg: u8,
        wide_slot: Option<u16>,
    ) -> Result<(), JsError> {
        let cur = self.cur;
        let scope_idx = self.funcs[cur].func_scope;
        let updated = self
            .funcs
            .get_mut(cur)
            .and_then(|ctx| ctx.scopes.get_mut(scope_idx))
            .is_some_and(|frame| frame.update_param_slot(atom, reg, wide_slot));
        if updated {
            self.invalidate_snapshot(cur);
            return Ok(());
        }
        self.bind_local_slot(atom, BindingKind::Param, reg, wide_slot, 0, false, false)
    }

    /// Leaves out `var arguments`, which starts with the object of the call and so shares its
    /// register. A function of that name takes the place of the object instead.
    pub(super) fn without_own_object(
        &self,
        mut hoisted: SmallVec<[(Atom, BindingKind); 8]>,
        has_object: bool,
    ) -> SmallVec<[(Atom, BindingKind); 8]> {
        let name = self.atom_arguments;
        if has_object && !hoisted.contains(&(name, BindingKind::Function)) {
            hoisted.retain(|&mut (atom, _)| atom != name);
        }
        hoisted
    }

    /// Binds the register for the arguments object unless a parameter or declaration owns
    /// the name; the caller emits `CreateArguments` into the returned register.
    #[optimize(size)]
    pub(super) fn bind_arguments_object(
        &mut self,
        needed: bool,
        span: Span,
    ) -> Result<Option<u8>, JsError> {
        if !needed || self.local_binding(self.atom_arguments).is_some() {
            return Ok(None);
        }
        let reg = self.alloc_hidden_local(span)?;
        self.bind_local(
            self.atom_arguments,
            BindingKind::Arguments,
            reg,
            0,
            false,
            false,
        )?;
        Ok(Some(reg))
    }

    /// Variables otherwise start right after the parameters, where further arguments arrive.
    /// Leaving a few registers unused lets those arguments stay until they are passed on.
    pub(super) fn keep_arguments(&mut self, span: Span) -> Result<u8, JsError> {
        let params = self.ctx().param_count;
        let kept = params.max(KEPT_ARGUMENTS);
        self.alloc_hidden_locals(kept - params, span)?;
        Ok(kept as u8)
    }

    /// Binds a hidden local for `new.target`, where inner arrows and direct eval can find it.
    pub(super) fn bind_new_target(
        &mut self,
        needed: bool,
        span: Span,
    ) -> Result<Option<u8>, JsError> {
        if !needed {
            return Ok(None);
        }
        let reg = self.alloc_hidden_local(span)?;
        let atom = self.atom_new_target;
        self.bind_local(atom, BindingKind::Const, reg, 0, false, false)?;
        Ok(Some(reg))
    }

    /// Allocates the hidden register that holds a sloppy function's eval variable scope node.
    pub(super) fn bind_variable_object(
        &mut self,
        needed: bool,
        span: Span,
    ) -> Result<Option<u8>, JsError> {
        if !needed {
            return Ok(None);
        }
        Ok(Some(self.alloc_hidden_local(span)?))
    }

    /// Fills the registers of `arguments`, `new.target`, and the eval variable scope.
    /// Arguments past the last parameter arrive in the registers of the locals, so nothing
    /// may write to a local before this.
    pub(super) fn emit_call_objects(
        &mut self,
        arguments: Option<u8>,
        new_target: Option<u8>,
        variable_object: Option<u8>,
        payload: u32,
        span: Span,
    ) {
        if let Some(reg) = arguments {
            match self.ctx().kept_arguments {
                0 => self.emit_ext(ExtOp::CreateArguments, u16::from(reg), payload, span),
                kept => self.emit_abc(Opcode::KeepArguments, reg, kept, 0, span),
            }
        }
        if let Some(reg) = self.ctx().arguments_length_reg {
            self.emit_ext(ExtOp::GetArgumentsLength, u16::from(reg), 0, span);
        }
        if let Some(reg) = new_target {
            self.emit_ext(ExtOp::GetNewTarget, u16::from(reg), 0, span);
        }
        if let Some(reg) = variable_object {
            let payload = 0xFFu32 | (u32::from(SCOPE_FROM_CLOSURE) << 8);
            self.emit_ext(ExtOp::PushScope, u16::from(reg), payload, span);
        }
    }

    #[optimize(size)]
    pub(crate) fn is_arguments_length(&self, expr: ExprId) -> bool {
        let ExprKind::Member {
            object,
            property: MemberProp::Ident(atom),
            optional: false,
        } = self.arena.expr(expr).kind
        else {
            return false;
        };
        let inner = crate::compiler::expr::unwrap_paren(self.arena, object);
        self.ctx().arguments_length_reg.is_some()
            && atom == Atom::LENGTH
            && matches!(
                self.arena.expr(inner).kind,
                ExprKind::Identifier(name) if name == self.atom_arguments
            )
    }

    pub(crate) fn indexed_arguments_reg(&self, object: ExprId) -> Option<u8> {
        if self.ctx().kept_arguments == 0 || self.ctx().arguments_length_reg.is_none() {
            return None;
        }
        let inner = crate::compiler::expr::unwrap_paren(self.arena, object);
        let is_args = matches!(
            self.arena.expr(inner).kind,
            ExprKind::Identifier(name) if name == self.atom_arguments
        );
        let binding = self
            .local_binding(self.atom_arguments)
            .filter(|_| is_args)?;
        (binding.kind == BindingKind::Arguments).then_some(binding.reg)
    }

    pub(crate) fn is_indexed_arguments(&self, expr: ExprId) -> bool {
        let ExprKind::Member {
            object,
            property: MemberProp::Expr(_),
            optional: false,
        } = self.arena.expr(expr).kind
        else {
            return false;
        };
        self.indexed_arguments_reg(object).is_some()
    }

    fn argument_key_reg(&mut self, key_expr: ExprId, span: Span) -> Result<(u16, u8), JsError> {
        let mark = self.temp_mark();
        let key_reg = match self.try_direct_local(key_expr)? {
            Some(reg) => reg,
            None => {
                let tmp = self.alloc_temp(span)?;
                self.compile_expr_to(key_expr, tmp)?;
                tmp
            }
        };
        Ok((mark, key_reg))
    }

    #[optimize(size)]
    pub(crate) fn emit_get_argument(
        &mut self,
        dst: u8,
        list_reg: u8,
        key_expr: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let header = u16::from(dst) | (u16::from(list_reg) << 8);
        if let Some(value) = self.const_expr_value(key_expr)
            && let Some(index) = value.as_i32()
            && (0..=i32::from(u16::MAX)).contains(&index)
        {
            let payload = crate::vm::arguments::ARG_INDEX_IMM | (index as u32);
            self.emit_ext(ExtOp::GetArgument, header, payload, span);
            return Ok(());
        }
        let (mark, key_reg) = self.argument_key_reg(key_expr, span)?;
        self.emit_ext(ExtOp::GetArgument, header, u32::from(key_reg), span);
        self.free_temps(mark);
        Ok(())
    }

    #[optimize(size)]
    pub(super) fn setup_virtual_rest(
        &mut self,
        fn_id: FnId,
        plans: &[ParamPlan],
        uses_arguments: bool,
        spill_params: bool,
        span: Span,
    ) -> Result<(), JsError> {
        if uses_arguments || spill_params {
            return Ok(());
        }
        let func = &self.arena.functions[fn_id.0 as usize];
        if func.is_generator || func.is_async || func.has_direct_eval {
            return Ok(());
        }
        let Some((last, leading_plans)) = plans.split_last() else {
            return Ok(());
        };
        let ParamKind::Rest(leading) = last.kind else {
            return Ok(());
        };
        if leading > 64
            || !leading_plans
                .iter()
                .all(|p| matches!(p.kind, ParamKind::Simple))
        {
            return Ok(());
        }
        let PatKind::Rest(inner) = self.arena.pat(last.pat).kind else {
            return Ok(());
        };
        let PatKind::Ident(rest_atom) = self.arena.pat(inner).kind else {
            return Ok(());
        };
        if func.name == Some(rest_atom) {
            return Ok(());
        }
        match crate::compiler::analyze::analyze_function(self, fn_id, None, Some(rest_atom))?
            .rest
            .unwrap_or(crate::compiler::analyze::RestUse::Array)
        {
            crate::compiler::analyze::RestUse::Array => Ok(()),
            crate::compiler::analyze::RestUse::LengthOnly => {
                self.ctx_mut().virtual_rest = Some(VirtualRest {
                    atom: rest_atom,
                    leading: leading as u8,
                    obj_reg: last.slot,
                    length_only: true,
                });
                Ok(())
            }
            crate::compiler::analyze::RestUse::Kept => {
                self.alloc_hidden_locals(KEPT_ARGUMENTS - 1, span)?;
                let obj_reg = self.alloc_hidden_local(span)?;
                self.bind_param_name(rest_atom, obj_reg)?;
                self.ctx_mut().virtual_rest = Some(VirtualRest {
                    atom: rest_atom,
                    leading: leading as u8,
                    obj_reg,
                    length_only: false,
                });
                Ok(())
            }
        }
    }

    pub(super) fn emit_rest_entry(&mut self, slot: u8, leading: u16, span: Span) {
        if let Some(rest) = self.ctx().virtual_rest {
            let mode = if rest.length_only {
                crate::compiler::bytecode::REST_LENGTH_ONLY
            } else {
                rest.leading + KEPT_ARGUMENTS as u8
            };
            let arg0 = u16::from(rest.obj_reg) | (u16::from(mode) << 8);
            self.emit_ext(ExtOp::RestParams, arg0, u32::from(rest.leading), span);
            return;
        }
        self.emit_ext(ExtOp::RestParams, u16::from(slot), u32::from(leading), span);
    }

    pub(crate) fn is_virtual_rest_ident(&self, expr: ExprId) -> Option<VirtualRest> {
        let rest = self.ctx().virtual_rest?;
        let inner = crate::compiler::expr::unwrap_paren(self.arena, expr);
        matches!(
            self.arena.expr(inner).kind,
            ExprKind::Identifier(name) if name == rest.atom
        )
        .then_some(rest)
    }

    pub(crate) fn virtual_rest_length(&self, expr: ExprId) -> Option<VirtualRest> {
        let ExprKind::Member {
            object,
            property: MemberProp::Ident(atom),
            optional: false,
        } = self.arena.expr(expr).kind
        else {
            return None;
        };
        (atom == Atom::LENGTH)
            .then(|| self.is_virtual_rest_ident(object))
            .flatten()
    }

    pub(crate) fn is_indexed_rest(&self, expr: ExprId) -> bool {
        let ExprKind::Member {
            object,
            property: MemberProp::Expr(_),
            optional: false,
        } = self.arena.expr(expr).kind
        else {
            return false;
        };
        self.is_virtual_rest_ident(object)
            .is_some_and(|rest| !rest.length_only)
    }

    #[optimize(size)]
    pub(crate) fn trailing_virtual_rest<'b>(
        &self,
        arg_ids: &'b [ExprId],
    ) -> Option<(&'b [ExprId], VirtualRest)> {
        let rest = self.ctx().virtual_rest.filter(|rest| !rest.length_only)?;
        let (&last, prefix) = arg_ids.split_last()?;
        let ExprKind::Spread { arg } = self.arena.expr(last).kind else {
            return None;
        };
        self.is_virtual_rest_ident(arg)?;
        if prefix
            .iter()
            .any(|&id| matches!(self.arena.expr(id).kind, ExprKind::Spread { .. }))
        {
            return None;
        }
        Some((prefix, rest))
    }

    #[optimize(size)]
    pub(crate) fn emit_get_rest_element(
        &mut self,
        dst: u8,
        rest: VirtualRest,
        key_expr: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let header = u16::from(dst) | (u16::from(rest.obj_reg) << 8);
        let rest_bits = crate::vm::arguments::ARG_REST | (u32::from(rest.leading) << 23);
        if let Some(value) = self.const_expr_value(key_expr)
            && let Some(index) = value.as_i32()
            && (0..=i32::from(u16::MAX)).contains(&index)
        {
            let payload = rest_bits | crate::vm::arguments::ARG_INDEX_IMM | (index as u32);
            self.emit_ext(ExtOp::GetArgument, header, payload, span);
            return Ok(());
        }
        let (mark, key_reg) = self.argument_key_reg(key_expr, span)?;
        self.emit_ext(
            ExtOp::GetArgument,
            header,
            rest_bits | u32::from(key_reg),
            span,
        );
        self.free_temps(mark);
        Ok(())
    }

    #[optimize(size)]
    pub(crate) fn emit_rest_spread_call(
        &mut self,
        base: u8,
        prefix: &[ExprId],
        rest: VirtualRest,
        construct: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let first = base + if construct { 1 } else { 2 };
        for (index, &arg) in prefix.iter().enumerate() {
            self.compile_expr_to(arg, first + index as u8)?;
        }
        let arg0 = u16::from(base) | (u16::from(rest.obj_reg) << 8);
        let payload = u32::from(first)
            | (u32::from(prefix.len() as u8) << 8)
            | (u32::from(crate::compiler::bytecode::SPREAD_REST_MODE) << 16)
            | (u32::from(rest.leading) << 24);
        let op = if construct {
            ExtOp::ConstructSpread
        } else {
            ExtOp::CallSpread
        };
        self.emit_ext(op, arg0, payload, span);
        Ok(())
    }

    pub(crate) fn trailing_spread<'b>(&self, args: &'b [ExprId]) -> Option<(&'b [ExprId], ExprId)> {
        let (&last, prefix) = args.split_last()?;
        let ExprKind::Spread { arg: tail } = self.arena.expr(last).kind else {
            return None;
        };
        let has_earlier = prefix
            .iter()
            .any(|&id| matches!(self.arena.expr(id).kind, ExprKind::Spread { .. }));
        (!has_earlier).then_some((prefix, tail))
    }

    #[optimize(size)]
    pub(crate) fn emit_tail_spread_call(
        &mut self,
        base: u8,
        prefix: &[ExprId],
        tail: ExprId,
        construct: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let first = base + if construct { 1 } else { 2 };
        for (index, &arg) in prefix.iter().enumerate() {
            self.compile_expr_to(arg, first + index as u8)?;
        }
        self.compile_expr_to(tail, first + prefix.len() as u8)?;
        let payload = u32::from(first)
            | (u32::from(prefix.len() as u8) << 8)
            | (u32::from(crate::compiler::bytecode::SPREAD_TAIL_MODE) << 16);
        let op = if construct {
            ExtOp::ConstructSpread
        } else {
            ExtOp::CallSpread
        };
        self.emit_ext(op, u16::from(base), payload, span);
        Ok(())
    }

    #[optimize(size)]
    pub(super) fn bind_pattern_names_param(
        &mut self,
        pat: PatId,
        span: Span,
    ) -> Result<(), JsError> {
        let mut names = NameList::new();
        pattern_names(self.arena, pat, &mut names);
        for &(atom, _) in &names {
            if self.local_binding(atom).is_some() {
                continue;
            }
            let reg = self.alloc_hidden_local(span)?;
            self.bind_local(atom, BindingKind::Param, reg, 0, false, false)?;
        }
        Ok(())
    }

    /// Returns the current parameter-frame bindings as `(name, register)` pairs.
    pub(super) fn param_binding_regs(&self) -> Vec<(Atom, u8)> {
        let ctx = &self.funcs[self.cur];
        ctx.scopes
            .get(ctx.func_scope)
            .map(|frame| {
                frame
                    .owned_bindings()
                    .iter()
                    .filter(|binding| binding.atom != self.atom_this)
                    .map(|binding| (binding.atom, binding.reg))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(super) fn emit_params_prologue(
        &mut self,
        plans: &[ParamPlan],
        arguments_reg: Option<u8>,
        span: Span,
    ) -> Result<(), JsError> {
        self.ctx_mut().eval.in_params = true;
        let result = self.emit_params_prologue_inner(plans, arguments_reg, span);
        self.ctx_mut().eval.in_params = false;
        result
    }

    #[optimize(size)]
    fn emit_params_prologue_inner(
        &mut self,
        plans: &[ParamPlan],
        arguments_reg: Option<u8>,
        span: Span,
    ) -> Result<(), JsError> {
        let split = if Self::has_parameter_expressions(plans) {
            self.split_params_read_early(plans, span)?
        } else {
            SmallVec::new()
        };
        for plan in plans {
            let moved = split.contains(&plan.slot);
            match plan.kind {
                ParamKind::Simple if moved => {
                    self.bind_pattern_from_reg(plan.pat, plan.slot, span)?
                }
                ParamKind::Simple => {}
                ParamKind::Default(init) => {
                    self.emit_param_default(plan.pat, init, plan.slot, moved, span)?
                }
                ParamKind::Rest(leading) => {
                    if let Some(arguments_reg) = arguments_reg {
                        let payload =
                            (1u32 << 31) | (u32::from(arguments_reg) << 8) | u32::from(leading);
                        self.emit_ext(ExtOp::RestParams, u16::from(plan.slot), payload, span);
                    }
                    let inner = match self.arena.pat(plan.pat).kind {
                        PatKind::Rest(inner) => inner,
                        _ => PatId::NONE,
                    };
                    if !self.param_uses_slot(inner, moved) && !inner.is_none() {
                        self.bind_pattern_from_reg(inner, plan.slot, span)?;
                    }
                }
                ParamKind::Destructure => {
                    let span = self.arena.pat(plan.pat).span;
                    self.bind_pattern_from_reg(plan.pat, plan.slot, span)?;
                }
            }
        }
        Ok(())
    }

    /// Moves names read before their parameter ends into registers that start empty.
    /// Returns the vacated argument slots, which the prologue copies when their turn comes.
    fn split_params_read_early(
        &mut self,
        plans: &[ParamPlan],
        span: Span,
    ) -> Result<SmallVec<[u8; 32]>, JsError> {
        let mut decls = LexDecls::new();
        for plan in plans {
            declare_param_names(self.arena, plan.pat, BindingKind::Param, &mut decls);
        }
        analyze_params(
            self.arena,
            plans.iter().map(|plan| plan.pat),
            &mut decls,
            self.atom_eval,
        );
        let mut moved = SmallVec::new();
        for decl in decls.iter().filter(|decl| decl.needs_tdz) {
            let current = self
                .funcs
                .get(self.cur)
                .and_then(|ctx| ctx.scopes.get(ctx.func_scope))
                .and_then(|frame| frame.find(decl.atom))
                .map(|binding| binding.reg);
            let Some(current) = current else {
                continue;
            };
            let reg = if plans.iter().any(|plan| plan.slot == current) {
                moved.push(current);
                self.alloc_hidden_local(span)?
            } else {
                current
            };
            let cur = self.cur;
            let updated = self
                .funcs
                .get_mut(cur)
                .and_then(|ctx| ctx.scopes.get_mut(ctx.func_scope))
                .is_some_and(|frame| frame.update_param_tdz(decl.atom, reg, decl.init_pos));
            if updated {
                self.invalidate_snapshot(cur);
            }
            self.emit_load_prim(PrimKind::Empty, reg, span);
        }
        Ok(moved)
    }

    #[optimize(size)]
    fn emit_param_default(
        &mut self,
        pat: PatId,
        init: crate::parser::ast::ExprId,
        slot: u8,
        moved: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let inner = match self.arena.pat(pat).kind {
            PatKind::Default { pat: inner, .. } => inner,
            _ => pat,
        };
        let name = match self.arena.pat(inner).kind {
            PatKind::Ident(atom) => Some(atom),
            _ => None,
        };
        self.emit_default_if_undefined(init, slot, name, span)?;
        if !self.param_uses_slot(inner, moved) && !inner.is_none() {
            let span = self.arena.pat(inner).span;
            self.bind_pattern_from_reg(inner, slot, span)?;
        }
        Ok(())
    }

    fn param_uses_slot(&self, pat: PatId, moved: bool) -> bool {
        !moved && matches!(self.arena.pat(pat).kind, PatKind::Ident(_))
    }
    fn compile_root_body(
        &mut self,
        program: &Program,
        module: Option<ModulePart>,
        strict: bool,
    ) -> Result<(), JsError> {
        let name = self.atoms.intern(match module {
            Some(_) => "module",
            None => "script",
        });
        let strict_flag = strict || program.strict;
        self.push_func(None, strict_flag, false, name);
        self.ctx_mut().source_span = Span::new(0, u32::MAX);
        let mut flags = 0u16;
        if strict_flag {
            flags |= ChunkFlags::STRICT;
        }
        self.ctx_mut().flags = flags;
        let scope_idx = self.init_root_scope(0);
        self.ctx_mut().func_scope = scope_idx;
        self.bind_local(self.atom_this, BindingKind::Param, 0, 0, false, false)?;
        if let Some(part) = module {
            self.compile_module_root(program, part)?;
        } else {
            self.compile_script_root(program)?;
        }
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
        self.compile_root_body(program, module, strict)?;
        self.finalize_current()
    }

    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn compile_root_pending(
        &mut self,
        program: &Program,
        module: Option<ModulePart>,
        strict: bool,
    ) -> Result<Box<PendingChunk>, JsError> {
        self.compile_root_body(program, module, strict)?;
        let func = self.funcs.pop().ok_or_else(|| {
            JsError::new(ErrorKind::InternalError, "missing active compiler frame")
        })?;
        self.snapshot_cache.truncate(self.funcs.len());
        self.cur = func.parent.unwrap_or(0);
        Ok(Box::new(PendingChunk {
            func,
            length: None,
            pre_ptrs: (0, 0, 0),
        }))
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

#[cfg(test)]
mod tests {
    use crate::error::ErrorKind;
    use crate::eval_fresh;

    fn run(source: &str) -> String {
        eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    fn run_in_both_modes(body: &str, expected: &str) {
        for prefix in ["", "'use strict';"] {
            let source = format!(
                "{prefix} function probe(call) {{ try {{ return String(call()); }} \
                 catch (error) {{ return error instanceof ReferenceError ? 'tdz' : 'other'; }} }}\
                 {body}"
            );
            assert_eq!(run(&source), expected, "{source}");
        }
    }

    #[test]
    fn duplicate_sloppy_params_bind_last_argument() {
        let result = run("function f(x, x) { return x; } String(f(1, 2));");
        assert_eq!(result, "2");
    }

    #[test]
    fn non_simple_params_separate_body_var_bindings() {
        let result =
            run("function f(a = 1, b = () => a) { var a = 2; return a + ',' + b(); } String(f());");
        assert_eq!(result, "2,1");
        let error = eval_fresh("function f(a = () => b) { var b = 1; return a(); } f();")
            .expect_err("body var must not be visible from parameter scope");
        assert_eq!(error.kind, ErrorKind::ReferenceError);
    }

    #[test]
    fn arguments_object_is_visible_in_parameter_defaults() {
        let result = run("function f(a = arguments.length) { return a; } String(f(undefined, 2));");
        assert_eq!(result, "2");
    }

    #[test]
    fn defaults_reading_their_own_or_later_parameters_throw() {
        run_in_both_modes(
            "var x = 'outer', y = 'outer', calls = 0;\
             function own(x = x) { calls++; }\
             function later(x = y, y) { calls++; return x; }\
             [probe(() => own()), probe(() => later()), probe(() => later(undefined, 1)),\
             probe(() => later(2, 1)), calls].join()",
            "tdz,tdz,tdz,2,1",
        );
    }

    #[test]
    fn defaults_see_initialized_parameters_and_arguments() {
        run_in_both_modes(
            "function prior(a, b = a, c = b + 1) { return [a, b, c].join('-'); }\
             function count(a = arguments.length, b) { return a + ':' + b; }\
             function moved(x = y, y = 3) { return x + y; }\
             function copied(x = y, y = 3) { var y; return y; }\
             [prior(1), count(undefined, 2), moved(1), moved(1, 5), copied(1)].join()",
            "1-1-2,2:2,4,6,3",
        );
    }

    #[test]
    fn closures_in_defaults_observe_parameter_initialization() {
        run_in_both_modes(
            "function late(read = () => b, b = 2) { return read(); }\
             function early(read = () => b, b = read()) { return b; }\
             function own(f = () => f) { return typeof f(); }\
             var arrow = (a = b, b) => a;\
             var arrowLate = (read = () => b, b = 4) => read();\
             [late(), probe(() => early()), own(), probe(() => arrow(undefined, 1)),\
             arrowLate()].join()",
            "2,tdz,function,tdz,4",
        );
    }

    #[test]
    fn rest_and_pattern_parameters_keep_their_dead_zone() {
        run_in_both_modes(
            "function rest(a = b, ...b) { return a; }\
             function key({ [b]: a }, b) { return a; }\
             function element([a = b], b) { return a; }\
             function own({ a = a }) { return a; }\
             function write(a = (b = 1), b) { return b; }\
             function pair([a, b = a]) { return a + b; }\
             function short({ a, b = a }, c = a + b) { return c; }\
             [probe(() => rest()), probe(() => key({ k: 1 }, 'k')), probe(() => element([], 1)),\
             probe(() => own({})), probe(() => write()), pair([1]), short({ a: 2 })].join()",
            "tdz,tdz,tdz,tdz,tdz,2,4",
        );
    }
}
