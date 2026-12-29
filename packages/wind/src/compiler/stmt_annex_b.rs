// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Annex B block-level function declarations and switch lexical scoping.

use smallvec::SmallVec;

use super::Ctx;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::*;

impl Compiler<'_> {
    /// Copies a block-scoped function value to its Annex B outer var binding.
    #[optimize(size)]
    pub(super) fn emit_annex_b_function_update(
        &mut self,
        func: FnId,
        span: Span,
    ) -> Result<(), JsError> {
        if self.ctx().strict {
            return Ok(());
        }
        let node = &self.arena.functions[func.0 as usize];
        let Some(atom) = node.name.filter(|_| !node.is_generator && !node.is_async) else {
            return Ok(());
        };
        let eval_tail =
            self.ctx().eval.eval_script == Some(false) && self.ctx().eval.eval_vars.contains(&atom);
        if eval_tail && let Some(candidate) = self.eval_annex_b_write(atom) {
            let mark = self.temp_mark();
            let value_reg = self.slot_value_reg(candidate.reg, candidate.wide_slot, span)?;
            let result = self.store_eval_var(atom, value_reg, span);
            self.free_temps(mark);
            return result;
        }
        let Some(write) = self.annex_b_outer_write(atom) else {
            return Ok(());
        };
        let mark = self.temp_mark();
        let value_reg = self.slot_value_reg(write.source_reg, write.source_wide, span)?;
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
    #[optimize(size)]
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

    #[optimize(size)]
    /// Compiles a switch statement with its shared case-clause lexical scope.
    #[optimize(size)]
    pub(super) fn compile_switch_scoped(
        &mut self,
        discriminant: ExprId,
        cases: Range,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        let case_items: Vec<(ExprId, Range)> = arena
            .cases(cases)
            .iter()
            .map(|case| (case.test, case.consequent))
            .collect();
        let mut flat: SmallVec<[StmtId; 8]> = SmallVec::new();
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
        if let Some(exit) = exit {
            self.leave_lexical_scope(exit, span);
        }
        result
    }

    /// Allocates one label per case item and the label for the end of the switch.
    #[optimize(size)]
    fn switch_labels(&mut self, case_items: &[(ExprId, Range)]) -> (Vec<usize>, usize) {
        let labels: Vec<usize> = case_items.iter().map(|_| self.new_label()).collect();
        let end = self.new_label();
        (labels, end)
    }

    /// The label of the `default` case, which carries no test expression.
    fn default_case_label(case_items: &[(ExprId, Range)], labels: &[usize]) -> Option<usize> {
        let mut default = None;
        for (&(test, _), &label) in case_items.iter().zip(labels) {
            if test.is_none() {
                default = Some(label);
            }
        }
        default
    }

    #[optimize(size)]
    fn compile_switch_cases(
        &mut self,
        disc: u8,
        case_items: &[(ExprId, Range)],
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let (labels, end) = self.switch_labels(case_items);
        let default_label = Self::default_case_label(case_items, &labels);
        let (labels, end) = self.switch_labels(case_items);
        let default_label = Self::default_case_label(case_items, &labels);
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
    #[optimize(size)]
}
