// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Statement and control-flow codegen.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::{Compiler, FixupKind, PendingHandler};
use crate::compiler::scope::{
    analyze_lexicals, collect_block_lexicals, pattern_names, BindingKind, NameList, Resolved,
};
use crate::parser::PError as JsError;
use crate::error::{ErrorKind, Span};
use crate::parser::ast::*;

type R = Result<(), JsError>;

struct BlockExit {
    scope_idx: usize,
    start_reg: u8,
}

const STATE_NORMAL: i32 = 0;
const STATE_RETURN: i32 = 1;
const STATE_THROW: i32 = 2;
const STATE_JUMP_BASE: i32 = 3;

struct FinalizerFrame {
    state_reg: u8,
    value_reg: u8,
    finally_label: usize,
    break_base: usize,
    jumps: Vec<usize>,
}

/// Compile-time stack of enclosing `finally` blocks for the current function.
#[derive(Default)]
struct Ctx {
    finalizers: Vec<FinalizerFrame>,
}

fn stmt_terminates(a: &AstArena, s: StmtId) -> bool {
    if s.is_none() {
        return false;
    }
    match &a.stmt(s).kind {
        StmtKind::Return { .. } | StmtKind::Throw { .. } => true,
        StmtKind::Block { body } => a
            .stmt_items(*body)
            .last()
            .is_some_and(|&item| stmt_terminates(a, item)),
        StmtKind::If {
            consequent,
            alternate,
            ..
        } => {
            !alternate.is_none()
                && stmt_terminates(a, *consequent)
                && stmt_terminates(a, *alternate)
        }
        _ => false,
    }
}

impl<'a> Compiler<'a> {
    pub(crate) fn compile_statements(&mut self, stmts: &[StmtId]) -> Result<(), JsError> {
        let mut ctx = Ctx::default();
        self.compile_statements_with(stmts, &mut ctx)
    }

    fn compile_statements_with(&mut self, stmts: &[StmtId], ctx: &mut Ctx) -> Result<(), JsError> {
        for &stmt in stmts {
            self.compile_stmt_with(stmt, ctx)?;
        }
        Ok(())
    }

    fn enter_lexical_scope(
        &mut self,
        stmts: &[StmtId],
        decls: &mut crate::compiler::scope::LexDecls,
        span: Span,
    ) -> Result<BlockExit, JsError> {
        let start = self.ctx().locals_next as u8;
        let scope_idx = self.push_scope_frame(start);
        analyze_lexicals(self.arena, stmts, decls);
        let mut resets: smallvec::SmallVec<[u8; 4]> = smallvec::SmallVec::new();
        for &decl in decls.iter() {
            let needs_tdz = decl.kind.is_lexical() && decl.kind != BindingKind::Function;
            let reg = self.alloc_hidden_local(span)?;
            let tdz = needs_tdz && decl.needs_tdz;
            self.bind_local(decl.atom, decl.kind, reg, decl.init_pos, tdz, false)?;
            if tdz {
                resets.push(reg);
            }
        }
        for reg in resets {
            self.emit_load_prim(PrimKind::Empty, reg, span);
        }
        self.emit_block_functions(stmts, span)?;
        Ok(BlockExit {
            scope_idx,
            start_reg: start,
        })
    }

    fn leave_lexical_scope(&mut self, exit: BlockExit, span: Span) {
        if self.scope_has_captured(exit.scope_idx) {
            self.emit_ext(ExtOp::CloseUpvals, exit.start_reg as u16, 0, span);
        }
        self.pop_scope_frame();
    }

    fn emit_block_functions(&mut self, stmts: &[StmtId], span: Span) -> Result<(), JsError> {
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
                self.emit_mov(local.reg, tmp, span);
            }
            if !self.ctx().strict {
                self.emit_annex_b_outer(atom, tmp, span)?;
            }
            self.free_temps(mark);
        }
        Ok(())
    }

    fn emit_annex_b_outer(&mut self, atom: Atom, tmp: u8, span: Span) -> Result<(), JsError> {
        let Some(outer) = self.lookup_func_root(atom) else {
            return Ok(());
        };
        if outer.global {
            let idx = self.chunk_atom_idx(atom)?;
            self.emit_ext(ExtOp::SetGlobalIc, tmp as u16, idx as u32, span);
            return Ok(());
        }
        let Some(local) = self.local_binding(atom) else {
            return Ok(());
        };
        if outer.reg != local.reg {
            self.emit_mov(outer.reg, tmp, span);
        }
        Ok(())
    }

    fn compile_block_with(
        &mut self,
        body: Range,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        let stmts = arena.stmt_items(body);
        let mut decls = collect_block_lexicals(arena, stmts);
        if decls.is_empty() {
            return self.compile_statements_with(stmts, ctx);
        }
        let exit = self.enter_lexical_scope(stmts, &mut decls, span)?;
        let result = self.compile_statements_with(stmts, ctx);
        self.leave_lexical_scope(exit, span);
        result
    }

    pub(crate) fn compile_stmt(&mut self, stmt_id: StmtId) -> Result<(), JsError> {
        let mut ctx = Ctx::default();
        self.compile_stmt_with(stmt_id, &mut ctx)
    }

    fn compile_stmt_with(&mut self, stmt_id: StmtId, ctx: &mut Ctx) -> Result<(), JsError> {
        if stmt_id.is_none() {
            return Ok(());
        }
        let node = self.arena.stmt(stmt_id);
        let span = node.span;
        match &node.kind {
            StmtKind::Block { body } => self.compile_block_with(*body, span, ctx),
            StmtKind::Empty => Ok(()),
            StmtKind::Debugger => {
                self.emit_ext(ExtOp::Debugger, 0, 0, span);
                Ok(())
            }
            StmtKind::Expr { expr } => self.emit_discard_expr(*expr),
            StmtKind::VarDecl { kind, decls } => self.compile_var_decl(*kind, *decls, span),
            StmtKind::If {
                test,
                consequent,
                alternate,
            } => self.compile_if(*test, *consequent, *alternate, span, ctx),
            StmtKind::While { test, body } => self.compile_while(*test, *body, None, span, ctx),
            StmtKind::DoWhile { body, test } => {
                self.compile_do_while(*body, *test, None, span, ctx)
            }
            StmtKind::For {
                init,
                test,
                update,
                body,
            } => self.compile_for_stmt(init, *test, *update, *body, None, span, ctx),
            StmtKind::ForIn { left, right, body } => {
                self.compile_for_in(left, *right, *body, None, span, ctx)
            }
            StmtKind::ForOf {
                left, right, body, ..
            } => self.compile_for_of(left, *right, *body, None, span, ctx),
            StmtKind::Switch {
                discriminant,
                cases,
            } => self.compile_switch(*discriminant, *cases, span, ctx),
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => self.compile_try(*block, handler.as_ref(), *finalizer, span, ctx),
            StmtKind::Throw { arg } => self.compile_throw(*arg, span),
            StmtKind::Return { arg } => self.compile_return(*arg, span, ctx),
            StmtKind::Break { label } => self.compile_break_continue(*label, false, span, ctx),
            StmtKind::Continue { label } => self.compile_break_continue(*label, true, span, ctx),
            StmtKind::With { object, body } => self.compile_with(*object, *body, span, ctx),
            StmtKind::Labeled { label, body } => self.compile_labeled(*label, *body, span, ctx),
            StmtKind::FunctionDecl { .. } => Ok(()),
            StmtKind::ClassDecl { class } => self.compile_class_decl(*class, span),
        }
    }

    fn compile_var_decl(&mut self, kind: VarKind, decls: Range, span: Span) -> Result<(), JsError> {
        let arena = self.arena;
        for decl in arena.declarators(decls) {
            let (pat, init) = (decl.pat, decl.init);
            if init.is_none() {
                continue;
            }
            self.emit_decl_init(pat, init, kind, span)?;
        }
        Ok(())
    }

    fn emit_decl_init(
        &mut self,
        pat: PatId,
        init: ExprId,
        kind: VarKind,
        span: Span,
    ) -> Result<(), JsError> {
        let node = self.arena.pat(pat);
        if let PatKind::Ident(atom) = node.kind {
            if let Resolved::Local { reg, .. } = self.resolve_name(atom)? {
                let at = span.start;
                if matches!(kind, VarKind::Let | VarKind::Const) && at < node.span.end {
                    // Direct destination advance preserves zero-Mov initializers.
                }
                return self.compile_expr_to(init, reg);
            }
            let mark = self.temp_mark();
            let tmp = self.alloc_temp(span)?;
            let result = self.compile_expr_to(init, tmp);
            if result.is_ok() {
                self.store_ident_or_binding(atom, tmp, span)?;
            }
            self.free_temps(mark);
            return result;
        }
        let mark = self.temp_mark();
        let tmp = self.alloc_temp(span)?;
        let result = self.compile_expr_to(init, tmp);
        if result.is_ok() {
            self.bind_pattern_from_reg(pat, tmp, span)?;
        }
        self.free_temps(mark);
        result
    }

    fn store_ident_or_binding(
        &mut self,
        atom: Atom,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        match self.resolve_name(atom)? {
            Resolved::Local { reg, .. } => {
                self.emit_mov(reg, value_reg, span);
                Ok(())
            }
            Resolved::Upval { index, .. } => {
                self.emit_abx(Opcode::SetUpval, value_reg, index, span);
                Ok(())
            }
            Resolved::Global => {
                let idx = self.chunk_atom_idx(atom)?;
                self.emit_ext(ExtOp::SetGlobalIc, value_reg as u16, idx as u32, span);
                Ok(())
            }
        }
    }

    fn compile_if(
        &mut self,
        test: ExprId,
        consequent: StmtId,
        alternate: StmtId,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let else_label = self.new_label();
        let end_label = self.new_label();
        self.emit_branch_false(test, else_label, span)?;
        self.compile_stmt_with(consequent, ctx)?;
        if alternate.is_none() {
            self.bind_label(else_label);
            return Ok(());
        }
        if !stmt_terminates(self.arena, consequent) {
            self.emit_jmp_label(end_label, span);
        }
        self.bind_label(else_label);
        self.compile_stmt_with(alternate, ctx)?;
        self.bind_label(end_label);
        Ok(())
    }

    fn compile_while(
        &mut self,
        test: ExprId,
        body: StmtId,
        label: Option<Atom>,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let start = self.new_label();
        let end = self.new_label();
        self.bind_label(start);
        self.emit_branch_false(test, end, span)?;
        self.ctx_mut().break_stack.push((label, end, start));
        let result = self.compile_stmt_with(body, ctx);
        self.ctx_mut().break_stack.pop();
        result?;
        self.emit_jmp_label(start, span);
        self.bind_label(end);
        Ok(())
    }

    fn compile_do_while(
        &mut self,
        body: StmtId,
        test: ExprId,
        label: Option<Atom>,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let start = self.new_label();
        let cont = self.new_label();
        let end = self.new_label();
        self.bind_label(start);
        self.ctx_mut().break_stack.push((label, end, cont));
        let result = self.compile_stmt_with(body, ctx);
        self.ctx_mut().break_stack.pop();
        result?;
        self.bind_label(cont);
        self.emit_branch_false(test, end, span)?;
        self.emit_jmp_label(start, span);
        self.bind_label(end);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_for_stmt(
        &mut self,
        init: &ForInit,
        test: ExprId,
        update: ExprId,
        body: StmtId,
        label: Option<Atom>,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let lexical = match init {
            ForInit::Var(VarKind::Let | VarKind::Const, decls) => Some(*decls),
            _ => None,
        };
        let mut scope_exit = None;
        let mut per_iteration = None;
        if let Some(decls) = lexical {
            let start = self.ctx().locals_next as u8;
            let scope_idx = self.push_scope_frame(start);
            self.declare_loop_lexicals(decls, span)?;
            per_iteration = Some((scope_idx, start));
            scope_exit = Some(BlockExit {
                scope_idx,
                start_reg: start,
            });
        }
        let result =
            self.compile_for_rest(init, test, update, body, label, span, ctx, per_iteration);
        if let Some(exit) = scope_exit {
            self.leave_lexical_scope(exit, span);
        }
        result
    }

    fn declare_loop_lexicals(&mut self, decls: Range, span: Span) -> Result<(), JsError> {
        let pats: Vec<PatId> = self
            .arena
            .declarators(decls)
            .iter()
            .map(|d| d.pat)
            .collect();
        for pat in pats {
            let mut names = NameList::new();
            pattern_names(self.arena, pat, &mut names);
            for &(atom, _) in &names {
                let reg = self.alloc_hidden_local(span)?;
                self.bind_local(atom, BindingKind::Let, reg, 0, false, false)?;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_for_rest(
        &mut self,
        init: &ForInit,
        test: ExprId,
        update: ExprId,
        body: StmtId,
        label: Option<Atom>,
        span: Span,
        ctx: &mut Ctx,
        per_iteration: Option<(usize, u8)>,
    ) -> Result<(), JsError> {
        match init {
            ForInit::Expr(expr) => self.emit_discard_expr(*expr)?,
            ForInit::Var(kind, decls) => self.compile_var_decl(*kind, *decls, span)?,
            ForInit::None => {}
        }
        let test_label = self.new_label();
        let update_label = self.new_label();
        let end = self.new_label();
        self.bind_label(test_label);
        if !test.is_none() {
            self.emit_branch_false(test, end, span)?;
        }
        self.ctx_mut().break_stack.push((label, end, update_label));
        let result = self.compile_stmt_with(body, ctx);
        self.ctx_mut().break_stack.pop();
        result?;
        self.bind_label(update_label);
        if let Some((scope_idx, start_reg)) = per_iteration {
            self.emit_scope_close_if_captured(scope_idx, start_reg, span);
        }
        if !update.is_none() {
            self.emit_discard_expr(update)?;
        }
        self.emit_jmp_label(test_label, span);
        self.bind_label(end);
        Ok(())
    }

    fn compile_for_in(
        &mut self,
        left: &ForHead,
        right: ExprId,
        body: StmtId,
        label: Option<Atom>,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let scope_exit = self.enter_for_head_scope(left, span)?;
        let result = self.compile_for_in_body(left, right, body, label, span, ctx);
        if let Some(exit) = scope_exit {
            self.leave_lexical_scope(exit, span);
        }
        result
    }

    fn enter_for_head_scope(
        &mut self,
        left: &ForHead,
        span: Span,
    ) -> Result<Option<BlockExit>, JsError> {
        let ForHead::Var(kind @ (VarKind::Let | VarKind::Const), decls) = left else {
            return Ok(None);
        };
        let _ = kind;
        let start = self.ctx().locals_next as u8;
        let scope_idx = self.push_scope_frame(start);
        self.declare_loop_lexicals(*decls, span)?;
        Ok(Some(BlockExit {
            scope_idx,
            start_reg: start,
        }))
    }

    fn compile_for_in_body(
        &mut self,
        left: &ForHead,
        right: ExprId,
        body: StmtId,
        label: Option<Atom>,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let obj = self.alloc_temp(span)?;
        self.compile_expr_to(right, obj)?;
        let iter = self.alloc_hidden_local(span)?;
        self.emit_ext(ExtOp::ForInStart, iter as u16, obj as u32, span);
        let loop_label = self.new_label();
        let done = self.new_label();
        self.bind_label(loop_label);
        let iter_mark = self.temp_mark();
        let val = self.alloc_temp(span)?;
        let pc = self.ctx().code.len();
        self.emit_ext(
            ExtOp::ForInNext,
            (val as u16) | ((iter as u16) << 8),
            0,
            span,
        );
        self.add_fixup(pc, done, FixupKind::ExtRel24);
        let assigned = self.assign_for_head(left, val, span);
        if assigned.is_ok() {
            self.ctx_mut().break_stack.push((label, done, loop_label));
            let body_result = self.compile_stmt_with(body, ctx);
            self.ctx_mut().break_stack.pop();
            if let Err(err) = body_result {
                self.free_temps(iter_mark);
                self.free_temps(mark);
                return Err(err);
            }
        }
        self.free_temps(iter_mark);
        assigned?;
        self.emit_jmp_label(loop_label, span);
        self.bind_label(done);
        self.emit_ext(ExtOp::IterClose, iter as u16, 0, span);
        self.free_temps(mark);
        Ok(())
    }

    fn assign_for_head(&mut self, left: &ForHead, val: u8, span: Span) -> Result<(), JsError> {
        match left {
            ForHead::Var(_, decls) => {
                if let Some(decl) = self.arena.declarators(*decls).first() {
                    self.bind_pattern_from_reg(decl.pat, val, span)?;
                }
                Ok(())
            }
            ForHead::Expr(expr) => self.assign_destructure_expr(*expr, val, span),
        }
    }

    fn compile_for_of(
        &mut self,
        left: &ForHead,
        right: ExprId,
        body: StmtId,
        label: Option<Atom>,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let scope_exit = self.enter_for_head_scope(left, span)?;
        let result = self.compile_for_of_body(left, right, body, label, span, ctx);
        if let Some(exit) = scope_exit {
            self.leave_lexical_scope(exit, span);
        }
        result
    }

    fn compile_for_of_body(
        &mut self,
        left: &ForHead,
        right: ExprId,
        body: StmtId,
        label: Option<Atom>,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let obj = self.alloc_temp(span)?;
        self.compile_expr_to(right, obj)?;
        let iter = self.alloc_hidden_local(span)?;
        self.emit_ext(ExtOp::GetIter, iter as u16, obj as u32, span);
        let loop_label = self.new_label();
        let done = self.new_label();
        self.bind_label(loop_label);
        let iter_mark = self.temp_mark();
        let val = self.alloc_temp(span)?;
        let pc = self.ctx().code.len();
        self.emit_ext(
            ExtOp::IterNext,
            (val as u16) | ((iter as u16) << 8),
            0,
            span,
        );
        self.add_fixup(pc, done, FixupKind::ExtRel24);
        let assigned = self.assign_for_head(left, val, span);
        if assigned.is_ok() {
            self.ctx_mut().break_stack.push((label, done, loop_label));
            let body_result = self.compile_stmt_with(body, ctx);
            self.ctx_mut().break_stack.pop();
            if let Err(err) = body_result {
                self.free_temps(iter_mark);
                self.free_temps(mark);
                return Err(err);
            }
        }
        self.free_temps(iter_mark);
        assigned?;
        self.emit_jmp_label(loop_label, span);
        self.bind_label(done);
        self.emit_ext(ExtOp::IterClose, iter as u16, 0, span);
        self.free_temps(mark);
        Ok(())
    }

    fn compile_switch(
        &mut self,
        discriminant: ExprId,
        cases: Range,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let disc = self.alloc_hidden_local(span)?;
        self.compile_expr_to(discriminant, disc)?;
        let case_items: Vec<(ExprId, Range)> = self
            .arena
            .cases(cases)
            .iter()
            .map(|c| (c.test, c.consequent))
            .collect();
        let labels: Vec<usize> = case_items.iter().map(|_| self.new_label()).collect();
        let end = self.new_label();
        let mut default_label = None;
        let mut test_labels = Vec::new();
        for (index, (test, _)) in case_items.iter().enumerate() {
            if test.is_none() {
                default_label = Some(labels[index]);
            }
            test_labels.push(*test);
        }
        for (index, test) in test_labels.iter().enumerate() {
            if test.is_none() {
                continue;
            }
            let mark = self.temp_mark();
            let tmp = self.alloc_temp(span)?;
            self.compile_expr_to(*test, tmp)?;
            let cmp = self.alloc_temp(span)?;
            self.emit_abc(Opcode::StrictEq, cmp, disc, tmp, span);
            self.emit_jmp_if_true_label(cmp, labels[index], span);
            self.free_temps(mark);
        }
        let fallthrough_label = default_label.unwrap_or(end);
        self.emit_jmp_label(fallthrough_label, span);
        self.ctx_mut().break_stack.push((None, end, usize::MAX));
        let arena = self.arena;
        for (index, (_, consequent)) in case_items.iter().enumerate() {
            self.bind_label(labels[index]);
            let stmts = arena.stmt_items(*consequent);
            if let Err(err) = self.compile_statements_with(stmts, ctx) {
                self.ctx_mut().break_stack.pop();
                return Err(err);
            }
        }
        self.ctx_mut().break_stack.pop();
        self.bind_label(end);
        Ok(())
    }

    fn compile_try(
        &mut self,
        block: StmtId,
        handler: Option<&CatchClause>,
        finalizer: StmtId,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        if finalizer.is_none() {
            let Some(clause) = handler else {
                return self.compile_stmt_with(block, ctx);
            };
            let try_start = self.new_label();
            let try_end = self.new_label();
            let handler_label = self.new_label();
            let after = self.new_label();
            let catch_reg = self.alloc_hidden_local(span)?;
            self.bind_label(try_start);
            self.compile_stmt_with(block, ctx)?;
            self.bind_label(try_end);
            self.ctx_mut().handlers_pending.push(PendingHandler {
                try_start,
                try_end,
                handler: handler_label,
                catch_reg,
                is_finally: false,
            });
            self.emit_jmp_label(after, span);
            self.bind_label(handler_label);
            self.compile_catch_clause(clause, catch_reg, span, ctx)?;
            self.bind_label(after);
            return Ok(());
        }
        let try_start = self.new_label();
        let try_end = self.new_label();
        let catch_end = self.new_label();
        let trap_label = self.new_label();
        let finally_label = self.new_label();
        let catch_label = handler.map(|_| self.new_label());
        let state_reg = self.alloc_hidden_local(span)?;
        let value_reg = self.alloc_hidden_local(span)?;
        let throw_reg = self.alloc_hidden_local(span)?;
        let catch_reg = match catch_label {
            Some(_) => self.alloc_hidden_local(span)?,
            None => throw_reg,
        };
        ctx.finalizers.push(FinalizerFrame {
            state_reg,
            value_reg,
            finally_label,
            break_base: self.ctx().break_stack.len(),
            jumps: Vec::new(),
        });
        self.ctx_mut().handlers_pending.push(PendingHandler {
            try_start,
            try_end,
            handler: catch_label.unwrap_or(trap_label),
            catch_reg,
            is_finally: false,
        });
        self.bind_label(try_start);
        self.compile_stmt_with(block, ctx)?;
        self.bind_label(try_end);
        self.emit_number(state_reg, f64::from(STATE_NORMAL), span)?;
        self.emit_jmp_label(finally_label, span);
        if let Some(clause) = handler {
            let catch_label = catch_label.expect("catch label");
            self.bind_label(catch_label);
            self.ctx_mut().handlers_pending.push(PendingHandler {
                try_start: catch_label,
                try_end: catch_end,
                handler: trap_label,
                catch_reg: throw_reg,
                is_finally: false,
            });
            self.compile_catch_clause(clause, catch_reg, span, ctx)?;
            self.bind_label(catch_end);
            self.emit_number(state_reg, f64::from(STATE_NORMAL), span)?;
            self.emit_jmp_label(finally_label, span);
        }
        self.bind_label(trap_label);
        self.emit_mov(value_reg, throw_reg, span);
        self.emit_number(state_reg, f64::from(STATE_THROW), span)?;
        self.emit_jmp_label(finally_label, span);
        let frame = ctx.finalizers.pop().expect("finalizer frame");
        self.bind_label(finally_label);
        self.compile_stmt_with(finalizer, ctx)?;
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

    fn emit_finalizer_return(&mut self, ctx: &Ctx, value: u8, span: Span) -> R {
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

    fn emit_finalizer_jump(&mut self, ctx: &mut Ctx, index: usize, cont: bool, span: Span) -> R {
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

    fn compile_catch_clause(&mut self, cl: &CatchClause, reg: u8, span: Span, ctx: &mut Ctx) -> R {
        let scope_idx = self.push_scope_frame(self.ctx().locals_next as u8);
        let pat = cl.param;
        if !pat.is_none() {
            let node = self.arena.pat(pat);
            if let PatKind::Ident(atom) = node.kind {
                self.bind_local(atom, BindingKind::Catch, reg, 0, false, false)?;
            } else {
                let mut names = NameList::new();
                pattern_names(self.arena, pat, &mut names);
                for &(atom, _) in &names {
                    let local = self.alloc_hidden_local(span)?;
                    self.bind_local(atom, BindingKind::Catch, local, 0, false, false)?;
                }
                self.bind_pattern_from_reg(pat, reg, span)?;
            }
        }
        let result = self.compile_stmt_with(cl.body, ctx);
        if self.scope_has_captured(scope_idx) {
            let start = self.scope_start_reg(scope_idx);
            self.emit_ext(ExtOp::CloseUpvals, start as u16, 0, span);
        }
        self.pop_scope_frame();
        result
    }

    fn compile_throw(&mut self, arg: ExprId, span: Span) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let reg = self.alloc_temp(span)?;
        self.compile_expr_to(arg, reg)?;
        self.emit_ext(ExtOp::Throw, reg as u16, 0, span);
        self.free_temps(mark);
        Ok(())
    }

    fn compile_return(&mut self, arg: ExprId, span: Span, ctx: &Ctx) -> R {
        let mark = self.temp_mark();
        let finalized = ctx.finalizers.last().map(|frame| frame.value_reg);
        let reg = match finalized {
            Some(reg) => reg,
            None => self.alloc_temp(span)?,
        };
        if arg.is_none() {
            self.emit_undefined(reg, span);
        } else if let Some(local) = self.try_direct_local(arg)? {
            if finalized.is_some() {
                self.emit_mov(reg, local, span);
            } else {
                self.emit_abx(Opcode::Return, local, 0, span);
                self.free_temps(mark);
                return Ok(());
            }
        } else {
            self.compile_expr_to(arg, reg)?;
        }
        self.free_temps(mark);
        if finalized.is_some() {
            return self.emit_finalizer_return(ctx, reg, span);
        }
        self.emit_abx(Opcode::Return, reg, 0, span);
        Ok(())
    }

    fn compile_break_continue(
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
        self.emit_finalizer_jump(ctx, stack_index, is_cont, span)
    }

    fn compile_with(&mut self, object: ExprId, body: StmtId, span: Span, ctx: &mut Ctx) -> R {
        let mark = self.temp_mark();
        let obj = self.alloc_temp(span)?;
        self.compile_expr_to(object, obj)?;
        self.emit_ext(ExtOp::PushWith, obj as u16, 0, span);
        self.ctx_mut().flags |= ChunkFlags::HAS_DYNAMIC_ENV;
        let result = self.compile_stmt_with(body, ctx);
        self.emit_ext(ExtOp::PopWith, 0, 0, span);
        self.free_temps(mark);
        result
    }

    fn compile_labeled(&mut self, label: Atom, body: StmtId, span: Span, ctx: &mut Ctx) -> R {
        let is_loop = matches!(
            self.arena.stmt(body).kind,
            StmtKind::While { .. }
                | StmtKind::DoWhile { .. }
                | StmtKind::For { .. }
                | StmtKind::ForIn { .. }
                | StmtKind::ForOf { .. }
        );
        if is_loop {
            return self.compile_labeled_loop(label, body, span, ctx);
        }
        let end = self.new_label();
        self.ctx_mut()
            .break_stack
            .push((Some(label), end, usize::MAX));
        let result = self.compile_stmt_with(body, ctx);
        self.ctx_mut().break_stack.pop();
        result?;
        self.bind_label(end);
        Ok(())
    }

    fn compile_labeled_loop(&mut self, label: Atom, body: StmtId, span: Span, ctx: &mut Ctx) -> R {
        let node = self.arena.stmt(body);
        match &node.kind {
            StmtKind::While { test, body } => {
                self.compile_while(*test, *body, Some(label), node.span, ctx)
            }
            StmtKind::DoWhile { body, test } => {
                self.compile_do_while(*body, *test, Some(label), node.span, ctx)
            }
            StmtKind::For {
                init,
                test,
                update,
                body,
            } => self.compile_for_stmt(init, *test, *update, *body, Some(label), node.span, ctx),
            StmtKind::ForIn { left, right, body } => {
                self.compile_for_in(left, *right, *body, Some(label), node.span, ctx)
            }
            StmtKind::ForOf {
                left, right, body, ..
            } => self.compile_for_of(left, *right, *body, Some(label), node.span, ctx),
            _ => Ok(()),
        }
        .map_err(|err| err.with_span(span))
    }

    fn compile_class_decl(&mut self, class: ClassId, span: Span) -> Result<(), JsError> {
        let name = self.arena.classes[class.0 as usize].name;
        let Some(atom) = name else {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "anonymous class declaration",
            ));
        };
        if let Resolved::Local { reg, .. } = self.resolve_name(atom)? {
            return self.compile_class_into(class, reg, span);
        }
        let mark = self.temp_mark();
        let tmp = self.alloc_temp(span)?;
        let result = self.compile_class_into(class, tmp, span);
        if result.is_ok() {
            self.store_ident_or_binding(atom, tmp, span)?;
        }
        self.free_temps(mark);
        result
    }
}
