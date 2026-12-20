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

struct BlockExit {
    scope_idx: usize,
    start_reg: u8,
}

impl<'a> Compiler<'a> {
    pub(crate) fn compile_statements(&mut self, stmts: &[StmtId]) -> Result<(), JsError> {
        for &stmt in stmts {
            self.compile_stmt(stmt)?;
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

    fn compile_block(&mut self, body: Range, span: Span) -> Result<(), JsError> {
        let arena = self.arena;
        let stmts = arena.stmt_items(body);
        let mut decls = collect_block_lexicals(arena, stmts);
        if decls.is_empty() {
            return self.compile_statements(stmts);
        }
        let exit = self.enter_lexical_scope(stmts, &mut decls, span)?;
        let result = self.compile_statements(stmts);
        self.leave_lexical_scope(exit, span);
        result
    }

    pub(crate) fn compile_stmt(&mut self, stmt_id: StmtId) -> Result<(), JsError> {
        if stmt_id.is_none() {
            return Ok(());
        }
        let node = self.arena.stmt(stmt_id);
        let span = node.span;
        match &node.kind {
            StmtKind::Block { body } => self.compile_block(*body, span),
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
            } => self.compile_if(*test, *consequent, *alternate, span),
            StmtKind::While { test, body } => self.compile_while(*test, *body, None, span),
            StmtKind::DoWhile { body, test } => self.compile_do_while(*body, *test, None, span),
            StmtKind::For {
                init,
                test,
                update,
                body,
            } => self.compile_for_stmt(init, *test, *update, *body, None, span),
            StmtKind::ForIn { left, right, body } => {
                self.compile_for_in(left, *right, *body, None, span)
            }
            StmtKind::ForOf {
                left, right, body, ..
            } => self.compile_for_of(left, *right, *body, None, span),
            StmtKind::Switch {
                discriminant,
                cases,
            } => self.compile_switch(*discriminant, *cases, span),
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => self.compile_try(*block, handler.as_ref(), *finalizer, span),
            StmtKind::Throw { arg } => self.compile_throw(*arg, span),
            StmtKind::Return { arg } => self.compile_return(*arg, span),
            StmtKind::Break { label } => self.compile_break_continue(*label, false, span),
            StmtKind::Continue { label } => self.compile_break_continue(*label, true, span),
            StmtKind::With { object, body } => self.compile_with(*object, *body, span),
            StmtKind::Labeled { label, body } => self.compile_labeled(*label, *body, span),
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
    ) -> Result<(), JsError> {
        let else_label = self.new_label();
        let end_label = self.new_label();
        self.emit_branch_false(test, else_label, span)?;
        self.compile_stmt(consequent)?;
        if alternate.is_none() {
            self.bind_label(else_label);
            return Ok(());
        }
        self.emit_jmp_label(end_label, span);
        self.bind_label(else_label);
        self.compile_stmt(alternate)?;
        self.bind_label(end_label);
        Ok(())
    }

    fn compile_while(
        &mut self,
        test: ExprId,
        body: StmtId,
        label: Option<Atom>,
        span: Span,
    ) -> Result<(), JsError> {
        let start = self.new_label();
        let end = self.new_label();
        self.bind_label(start);
        self.emit_branch_false(test, end, span)?;
        self.ctx_mut().break_stack.push((label, end, start));
        let result = self.compile_stmt(body);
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
    ) -> Result<(), JsError> {
        let start = self.new_label();
        let cont = self.new_label();
        let end = self.new_label();
        self.bind_label(start);
        self.ctx_mut().break_stack.push((label, end, cont));
        let result = self.compile_stmt(body);
        self.ctx_mut().break_stack.pop();
        result?;
        self.bind_label(cont);
        self.emit_branch_false(test, end, span)?;
        self.emit_jmp_label(start, span);
        self.bind_label(end);
        Ok(())
    }

    fn compile_for_stmt(
        &mut self,
        init: &ForInit,
        test: ExprId,
        update: ExprId,
        body: StmtId,
        label: Option<Atom>,
        span: Span,
    ) -> Result<(), JsError> {
        let lexical = match init {
            ForInit::Var(VarKind::Let | VarKind::Const, decls) => Some(*decls),
            _ => None,
        };
        let mut scope_exit = None;
        if let Some(decls) = lexical {
            let start = self.ctx().locals_next as u8;
            let scope_idx = self.push_scope_frame(start);
            self.declare_loop_lexicals(decls, span)?;
            scope_exit = Some(BlockExit {
                scope_idx,
                start_reg: start,
            });
        }
        let result = self.compile_for_rest(init, test, update, body, label, span);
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

    fn compile_for_rest(
        &mut self,
        init: &ForInit,
        test: ExprId,
        update: ExprId,
        body: StmtId,
        label: Option<Atom>,
        span: Span,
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
        let result = self.compile_stmt(body);
        self.ctx_mut().break_stack.pop();
        result?;
        self.bind_label(update_label);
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
    ) -> Result<(), JsError> {
        let scope_exit = self.enter_for_head_scope(left, span)?;
        let result = self.compile_for_in_body(left, right, body, label, span);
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
            let body_result = self.compile_stmt(body);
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
    ) -> Result<(), JsError> {
        let scope_exit = self.enter_for_head_scope(left, span)?;
        let result = self.compile_for_of_body(left, right, body, label, span);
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
            let body_result = self.compile_stmt(body);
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
            if let Err(err) = self.compile_statements(stmts) {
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
    ) -> Result<(), JsError> {
        let try_start = self.new_label();
        let try_end = self.new_label();
        let handler_label = self.new_label();
        let after = self.new_label();
        let catch_reg = self.alloc_hidden_local(span)?;
        self.bind_label(try_start);
        self.compile_stmt(block)?;
        self.bind_label(try_end);
        if handler.is_none() && finalizer.is_none() {
            return Ok(());
        }
        let normal_target = if finalizer.is_none() {
            after
        } else {
            let label = self.new_label();
            self.ctx_mut().handlers_pending.push(PendingHandler {
                try_start,
                try_end,
                handler: handler_label,
                catch_reg,
                is_finally: handler.is_none(),
            });
            self.emit_jmp_label(label, span);
            if let Some(clause) = handler {
                self.bind_label(handler_label);
                self.compile_catch_clause(clause, catch_reg, span)?;
            } else {
                self.bind_label(handler_label);
                self.compile_stmt(finalizer)?;
                self.emit_undefined(catch_reg, span);
                self.emit_ext(ExtOp::Throw, catch_reg as u16, 0, span);
            }
            self.bind_label(label);
            self.compile_stmt(finalizer)?;
            self.bind_label(after);
            return Ok(());
        };
        // Handler without finally path.
        self.ctx_mut().handlers_pending.push(PendingHandler {
            try_start,
            try_end,
            handler: handler_label,
            catch_reg,
            is_finally: false,
        });
        self.emit_jmp_label(normal_target, span);
        self.bind_label(handler_label);
        if let Some(clause) = handler {
            self.compile_catch_clause(clause, catch_reg, span)?;
        } else {
            self.compile_stmt(finalizer)?;
        }
        self.bind_label(after);
        Ok(())
    }

    fn compile_catch_clause(
        &mut self,
        clause: &CatchClause,
        catch_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let scope_idx = self.push_scope_frame(self.ctx().locals_next as u8);
        let pat = clause.param;
        let node = self.arena.pat(pat);
        if let PatKind::Ident(atom) = node.kind {
            self.bind_local(atom, BindingKind::Catch, catch_reg, 0, false, false)?;
        } else if !pat.is_none() {
            let mut names = NameList::new();
            pattern_names(self.arena, pat, &mut names);
            for &(atom, _) in &names {
                let reg = self.alloc_hidden_local(span)?;
                self.bind_local(atom, BindingKind::Catch, reg, 0, false, false)?;
            }
            self.bind_pattern_from_reg(pat, catch_reg, span)?;
        }
        let result = self.compile_stmt(clause.body);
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

    fn compile_return(&mut self, arg: ExprId, span: Span) -> Result<(), JsError> {
        let mark = self.temp_mark();
        if arg.is_none() {
            let reg = self.alloc_temp(span)?;
            self.emit_undefined(reg, span);
            self.emit_abx(Opcode::Return, reg, 0, span);
            self.free_temps(mark);
            return Ok(());
        }
        if let Some(reg) = self.try_direct_local(arg)? {
            self.emit_abx(Opcode::Return, reg, 0, span);
            self.free_temps(mark);
            return Ok(());
        }
        let reg = self.alloc_temp(span)?;
        self.compile_expr_to(arg, reg)?;
        self.emit_abx(Opcode::Return, reg, 0, span);
        self.free_temps(mark);
        Ok(())
    }

    fn compile_break_continue(
        &mut self,
        label: Option<Atom>,
        is_continue: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let target = self
            .ctx()
            .break_stack
            .iter()
            .rev()
            .find(|(name, _, cont)| {
                label.is_none_or(|atom| *name == Some(atom))
                    && (!is_continue || *cont != usize::MAX)
            })
            .map(|(_, brk, cont)| if is_continue { *cont } else { *brk })
            .ok_or_else(|| JsError::syntax("illegal break or continue target", span))?;
        self.emit_jmp_label(target, span);
        Ok(())
    }

    fn compile_with(&mut self, object: ExprId, body: StmtId, span: Span) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let obj = self.alloc_temp(span)?;
        self.compile_expr_to(object, obj)?;
        self.emit_ext(ExtOp::PushWith, obj as u16, 0, span);
        self.ctx_mut().flags |= ChunkFlags::HAS_DYNAMIC_ENV;
        let result = self.compile_stmt(body);
        self.emit_ext(ExtOp::PopWith, 0, 0, span);
        self.free_temps(mark);
        result
    }

    fn compile_labeled(&mut self, label: Atom, body: StmtId, span: Span) -> Result<(), JsError> {
        let is_loop = matches!(
            self.arena.stmt(body).kind,
            StmtKind::While { .. }
                | StmtKind::DoWhile { .. }
                | StmtKind::For { .. }
                | StmtKind::ForIn { .. }
                | StmtKind::ForOf { .. }
        );
        if is_loop {
            return self.compile_labeled_loop(label, body, span);
        }
        let end = self.new_label();
        self.ctx_mut()
            .break_stack
            .push((Some(label), end, usize::MAX));
        let result = self.compile_stmt(body);
        self.ctx_mut().break_stack.pop();
        result?;
        self.bind_label(end);
        Ok(())
    }

    fn compile_labeled_loop(
        &mut self,
        label: Atom,
        body: StmtId,
        span: Span,
    ) -> Result<(), JsError> {
        let node = self.arena.stmt(body);
        match &node.kind {
            StmtKind::While { test, body } => {
                self.compile_while(*test, *body, Some(label), node.span)
            }
            StmtKind::DoWhile { body, test } => {
                self.compile_do_while(*body, *test, Some(label), node.span)
            }
            StmtKind::For {
                init,
                test,
                update,
                body,
            } => self.compile_for_stmt(init, *test, *update, *body, Some(label), node.span),
            StmtKind::ForIn { left, right, body } => {
                self.compile_for_in(left, *right, *body, Some(label), node.span)
            }
            StmtKind::ForOf {
                left, right, body, ..
            } => self.compile_for_of(left, *right, *body, Some(label), node.span),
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
