// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Annex B block-level function declarations and switch lexical scoping.

use alloc::vec::Vec;

use smallvec::SmallVec;

use super::Ctx;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::expr::{branches::type_operand, unwrap_paren};
use crate::compiler::scope::{Resolved, analyze_switch_lexicals, collect_block_lexicals};
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::*;
use crate::value::Value;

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

    /// Whether every test is a constant, so that no test can change the value they compare with.
    /// A test that is missing marks the default clause.
    #[optimize(size)]
    fn has_constant_cases(&mut self, cases: Range) -> bool {
        let arena = self.arena;
        arena.cases(cases).iter().all(|case| {
            case.test.is_none()
                || matches!(arena.expr(case.test).kind, ExprKind::String(_))
                || self.const_expr_value(case.test).is_some()
        })
    }

    #[optimize(size)]
    fn typeof_switch_arg(
        &mut self,
        discriminant: ExprId,
        cases: Range,
    ) -> Result<Option<ExprId>, JsError> {
        let disc_id = unwrap_paren(self.arena, discriminant);
        let ExprKind::Unary {
            op: UnaryOp::Typeof,
            arg,
        } = self.arena.expr(disc_id).kind
        else {
            return Ok(None);
        };
        let arg_id = unwrap_paren(self.arena, arg);
        if let ExprKind::Identifier(atom) = self.arena.expr(arg_id).kind
            && matches!(
                self.resolve_name(atom)?,
                Resolved::Global | Resolved::Dynamic { .. }
            )
        {
            return Ok(None);
        }
        for case in self.arena.cases(cases).iter() {
            if case.test.is_none() {
                continue;
            }
            let test_id = unwrap_paren(self.arena, case.test);
            if !matches!(self.arena.expr(test_id).kind, ExprKind::String(_))
                && self.const_expr_value(case.test).is_none()
            {
                return Ok(None);
            }
        }
        Ok(Some(arg))
    }

    /// Compiles a switch statement with its shared case-clause lexical scope.
    #[inline(never)]
    #[optimize(size)]
    pub(super) fn compile_switch_scoped(
        &mut self,
        discriminant: ExprId,
        cases: Range,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let typeof_arg = self.typeof_switch_arg(discriminant, cases)?;
        let local = match typeof_arg {
            Some(arg) => self.try_direct_local(arg)?,
            None => match self.has_constant_cases(cases) {
                true => self.try_direct_local(discriminant)?,
                false => None,
            },
        };
        let disc = match local {
            Some(reg) => reg,
            None => {
                let reg = self.alloc_hidden_local(span)?;
                self.compile_expr_to(typeof_arg.unwrap_or(discriminant), reg)?;
                reg
            }
        };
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
        let result = match typeof_arg {
            Some(_) => self.compile_typeof_switch_cases(disc, &case_items, span, ctx),
            None => self.compile_switch_cases(disc, &case_items, span, ctx),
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
        self.emit_switch_bodies(case_items, &labels, end, ctx)
    }

    #[optimize(size)]
    fn compile_typeof_switch_cases(
        &mut self,
        disc: u8,
        case_items: &[(ExprId, Range)],
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let (labels, end) = self.switch_labels(case_items);
        let default_label = Self::default_case_label(case_items, &labels);
        let otherwise = default_label.unwrap_or(end);
        let mut targets = [otherwise; 8];
        let mut seen = 0u8;
        let mut single: Option<(u16, usize)> = None;
        for (&(test, _), &label) in case_items.iter().zip(&labels) {
            if test.is_none() {
                continue;
            }
            let test_id = unwrap_paren(self.arena, test);
            let ExprKind::String(name) = self.arena.expr(test_id).kind else {
                continue;
            };
            let Some(prim) = type_operand(self.strings.slice(name)) else {
                continue;
            };
            let index = usize::from(prim - PRIM_TYPE);
            let bit = 1u8 << index;
            if seen & bit != 0 {
                continue;
            }
            seen |= bit;
            targets[index] = label;
            single = Some((prim, label));
        }
        if seen.count_ones() >= 2 {
            self.ctx_mut().emit_typeof_table(disc, targets, span);
        } else {
            if let Some((prim, label)) = single {
                let header = encode_abx(Opcode::CmpPrimJmp, disc, prim);
                self.ctx_mut()
                    .emit_test(header, CompareTest::StrictEq, label, true, span);
            }
            self.emit_jmp_label(otherwise, span);
        }
        self.emit_switch_bodies(case_items, &labels, end, ctx)
    }

    #[optimize(size)]
    fn emit_switch_bodies(
        &mut self,
        case_items: &[(ExprId, Range)],
        labels: &[usize],
        end: usize,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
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
