// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Annex B block-level function declarations and switch lexical scoping.

use smallvec::SmallVec;

use super::Ctx;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::scope::{analyze_switch_lexicals, collect_block_lexicals, has_annex_b_function};
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::*;
use crate::value::Value;

impl Compiler<'_> {
    /// Initializes block-scoped function bindings at block entry.
    pub(super) fn emit_block_functions(
        &mut self,
        stmts: &[StmtId],
        span: Span,
    ) -> Result<(), JsError> {
        for &stmt_id in stmts {
            let StmtKind::FunctionDecl { func } = &self.arena.stmt(stmt_id).kind else {
                continue;
            };
            let func = *func;
            let name = self.arena.functions[func.0 as usize].name;
            let Some(atom) = name else {
                continue;
            };
            let mark = self.temp_mark();
            let tmp = self.alloc_temp(span)?;
            self.compile_closure_into(func, tmp, span)?;
            if let Some(local) = self.local_binding(atom)
                && !local.global
            {
                match local.wide_slot {
                    Some(slot) => self.emit_set_wide_local(tmp, slot, span),
                    None => self.emit_mov(local.reg, tmp, span),
                }
            }
            self.free_temps(mark);
        }
        Ok(())
    }

    /// Restores the arguments object when a block function named `arguments` hoisted.
    pub(super) fn ensure_annex_b_arguments(&mut self, stmts: &[StmtId]) -> Result<(), JsError> {
        let done = ChunkFlags::ARROW | ChunkFlags::NEEDS_ARGUMENTS;
        if self.ctx().strict || self.ctx().flags & done != 0 {
            return Ok(());
        }
        let atom = self.atom_arguments;
        if !has_annex_b_function(self.arena, stmts, atom) {
            return Ok(());
        }
        let Some((reg, wide)) = self.retype_root_var_as_arguments() else {
            return Ok(());
        };
        self.ctx_mut().flags |= ChunkFlags::NEEDS_ARGUMENTS;
        let span = stmts
            .first()
            .map(|&stmt| self.arena.stmt(stmt).span)
            .unwrap_or_default();
        match wide {
            Some(slot) => {
                let mark = self.temp_mark();
                let tmp = self.alloc_temp(span)?;
                self.emit_ext(ExtOp::CreateArguments, u16::from(tmp), 0, span);
                self.emit_set_wide_local(tmp, slot, span);
                self.free_temps(mark);
            }
            None => self.emit_ext(ExtOp::CreateArguments, reg as u16, 0, span),
        }
        Ok(())
    }

    /// Copies a block-scoped function value to its Annex B outer var binding.
    pub(super) fn emit_annex_b_function_update(
        &mut self,
        func: FnId,
        span: Span,
    ) -> Result<(), JsError> {
        if self.ctx().strict {
            return Ok(());
        }
        let node = &self.arena.functions[func.0 as usize];
        if node.is_generator || node.is_async {
            return Ok(());
        }
        let Some(atom) = node.name else {
            return Ok(());
        };
        let eval_tail =
            self.ctx().eval.eval_script == Some(false) && self.ctx().eval.eval_vars.contains(&atom);
        if eval_tail && let Some(candidate) = self.eval_annex_b_write(atom) {
            let mark = self.temp_mark();
            let value_reg = match candidate.wide_slot {
                Some(slot) => {
                    let tmp = self.alloc_temp(span)?;
                    self.emit_get_wide_local(tmp, slot, span);
                    tmp
                }
                None => candidate.reg,
            };
            let result = self.store_eval_var(atom, value_reg, span);
            self.free_temps(mark);
            return result;
        }
        let Some(write) = self.annex_b_outer_write(atom) else {
            return Ok(());
        };
        let mark = self.temp_mark();
        let value_reg = match write.source_wide {
            Some(slot) => {
                let tmp = self.alloc_temp(span)?;
                self.emit_get_wide_local(tmp, slot, span);
                tmp
            }
            None => write.source_reg,
        };
        if write.target.global {
            let idx = self.chunk_atom_idx(atom)?;
            self.emit_ext(ExtOp::SetGlobalIc, value_reg as u16, idx as u32, span);
        } else {
            match write.target.wide_slot {
                Some(slot) => self.emit_set_wide_local(value_reg, slot, span),
                None => self.emit_mov(write.target.reg, value_reg, span),
            }
        }
        self.free_temps(mark);
        Ok(())
    }

    /// Compiles a single-statement function declaration in an if clause.
    pub(super) fn compile_implicit_block_function(
        &mut self,
        stmt: StmtId,
        span: Span,
    ) -> Result<(), JsError> {
        let StmtKind::FunctionDecl { func } = &self.arena.stmt(stmt).kind else {
            return Ok(());
        };
        let func = *func;
        let stmts = [stmt];
        let mut decls = collect_block_lexicals(self.arena, &stmts);
        let exit = self.enter_lexical_scope(&stmts, &mut decls, span)?;
        let result = self.emit_annex_b_function_update(func, span);
        self.leave_lexical_scope(exit, span);
        result
    }

    /// Whether every test is a constant, so that no test can change the value they compare with.
    /// A test that is missing marks the default clause.
    fn has_constant_cases(&mut self, cases: Range) -> bool {
        let arena = self.arena;
        arena.cases(cases).iter().all(|case| {
            case.test.is_none()
                || matches!(arena.expr(case.test).kind, ExprKind::String(_))
                || self.const_expr_value(case.test).is_some()
        })
    }

    /// Compiles a switch statement with its shared case-clause lexical scope.
    pub(super) fn compile_switch_scoped(
        &mut self,
        discriminant: ExprId,
        cases: Range,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let local = match self.has_constant_cases(cases) {
            true => self.try_direct_local(discriminant)?,
            false => None,
        };
        let disc = match local {
            Some(reg) => reg,
            None => {
                let reg = self.alloc_hidden_local(span)?;
                self.compile_expr_to(discriminant, reg)?;
                reg
            }
        };
        let arena = self.arena;
        let case_items: Vec<(ExprId, Range)> = arena
            .cases(cases)
            .iter()
            .map(|case| (case.test, case.consequent))
            .collect();
        let mut flat: SmallVec<[StmtId; 16]> = SmallVec::new();
        for &(_, consequent) in &case_items {
            flat.extend(arena.stmt_items(consequent).iter().copied());
        }
        let mut decls = collect_block_lexicals(arena, &flat);
        let eval_atom = self.atom_eval;
        analyze_switch_lexicals(arena, &case_items, span.end, &mut decls, eval_atom);
        let exit = if decls.is_empty() {
            None
        } else {
            Some(self.enter_lexical_scope(&flat, &mut decls, span)?)
        };
        let result = self.compile_switch_cases(disc, &case_items, span, ctx);
        if let Some(exit) = exit {
            self.leave_lexical_scope(exit, span);
        }
        result
    }

    fn compile_switch_cases(
        &mut self,
        disc: u8,
        case_items: &[(ExprId, Range)],
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let labels: Vec<usize> = case_items.iter().map(|_| self.new_label()).collect();
        let end = self.new_label();
        let mut default_label = None;
        for ((test, _), &label) in case_items.iter().zip(labels.iter()) {
            if test.is_none() {
                default_label = Some(label);
            }
        }
        // Constants run no code, so a row of them can be tested at once. Any other test has to
        // wait until all the cases above it have failed.
        let mut constants: Vec<(Value, usize)> = Vec::new();
        for (&(test, _), &label) in case_items.iter().zip(&labels) {
            if test.is_none() {
                continue;
            }
            if let Some(constant) = self.strict_constant(test)? {
                constants.push((constant, label));
                continue;
            }
            if !constants.is_empty() {
                let next = self.new_label();
                self.emit_constant_cases(disc, &constants, next, span);
                self.bind_label(next);
                constants.clear();
            }
            let mark = self.temp_mark();
            let value = self.operand_reg(test)?.0;
            self.emit_register_test(CompareTest::StrictEq, (disc, value), label, true, span);
            self.free_temps(mark);
        }
        let otherwise = default_label.unwrap_or(end);
        if self.emit_constant_cases(disc, &constants, otherwise, span) {
            self.emit_jmp_label(otherwise, span);
        }
        self.push_break_target(None, end, usize::MAX);
        let arena = self.arena;
        for (index, (_, consequent)) in case_items.iter().enumerate() {
            self.bind_label(labels[index]);
            let stmts = arena.stmt_items(*consequent);
            if let Err(err) = self.compile_statements_with(stmts, ctx) {
                self.pop_break_target();
                return Err(err);
            }
        }
        self.pop_break_target();
        self.bind_label(end);
        Ok(())
    }

    fn emit_constant_cases(
        &mut self,
        disc: u8,
        cases: &[(Value, usize)],
        miss: usize,
        span: Span,
    ) -> bool {
        let strings = &mut self.heap.strings;
        self.funcs[self.cur].emit_constant_cases(strings, disc, cases, miss, span)
    }
}
