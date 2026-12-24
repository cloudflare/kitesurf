// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Statement and control-flow codegen.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::{Compiler, FixupKind};
use crate::compiler::expr::unwrap_paren;
use crate::compiler::scope::{
    analyze_for_decl_lexicals, analyze_lexicals, collect_block_lexicals, expr_references_any,
    pattern_names, BindingKind, LexDecl, LexDecls, NameList, Resolved,
};
use crate::parser::PError as JsError;
use crate::error::{ErrorKind, Span};
use crate::parser::ast::*;

#[path = "for_await.rs"]
mod for_await;

#[path = "stmt_with.rs"]
mod stmt_with;

#[path = "stmt_using.rs"]
mod stmt_using;

#[path = "stmt_annex_b.rs"]
mod stmt_annex_b;

#[path = "stmt_completion.rs"]
mod stmt_completion;

#[path = "stmt_try.rs"]
mod stmt_try;

#[path = "stmt_labels.rs"]
mod stmt_labels;

use stmt_using::{collect_using_range_entries, collect_using_stmt_entries, UsingScope};

type R = Result<(), JsError>;
type LoopResets = smallvec::SmallVec<[(u8, Option<u16>); 4]>;

/// Labels of a `while` or `for` loop. `start` is only bound when the test comes last.
/// The body jumps to `end` for `break`.
struct LoopHead {
    start: usize,
    test: usize,
    end: usize,
    tests_last: bool,
}

pub(super) struct BlockExit {
    scope_idx: usize,
    start_reg: u8,
}

const STATE_NORMAL: i32 = 0;
const STATE_RETURN: i32 = 1;
const STATE_THROW: i32 = 2;
const STATE_JUMP_BASE: i32 = 3;

#[derive(Clone, Copy)]
pub(super) enum YieldCleanup {
    Iterator(super::pattern::IterState),
    Finally { state: u8, value: u8, label: usize },
}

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
    using_scopes: Vec<UsingScope>,
    completion: Option<u8>,
}

#[optimize(size)]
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
            let mut consequent = *consequent;
            let mut alternate = *alternate;
            loop {
                if alternate.is_none() || !stmt_terminates(a, consequent) {
                    return false;
                }
                let StmtKind::If {
                    consequent: next_consequent,
                    alternate: next_alternate,
                    ..
                } = a.stmt(alternate).kind
                else {
                    return stmt_terminates(a, alternate);
                };
                consequent = next_consequent;
                alternate = next_alternate;
            }
        }
        _ => false,
    }
}

#[optimize(size)]
fn is_iteration_stmt(kind: &StmtKind) -> bool {
    matches!(
        kind,
        StmtKind::While { .. }
            | StmtKind::DoWhile { .. }
            | StmtKind::For { .. }
            | StmtKind::ForIn { .. }
            | StmtKind::ForOf { .. }
    )
}

#[optimize(size)]
pub(super) fn lexical_for_head(left: &ForHead) -> Option<(VarKind, Range)> {
    match left {
        ForHead::Var(
            kind @ (VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing),
            decls,
        ) => Some((*kind, *decls)),
        _ => None,
    }
}

#[optimize(size)]
pub(super) fn lexical_binding_kind(kind: VarKind) -> BindingKind {
    if kind == VarKind::Let {
        BindingKind::Let
    } else {
        BindingKind::Const
    }
}

impl<'a> Compiler<'a> {
    /// Returns a register that holds the value of a fast or wide local.
    #[optimize(size)]
    pub(crate) fn slot_value_reg(
        &mut self,
        reg: u8,
        wide: Option<u16>,
        span: Span,
    ) -> Result<u8, JsError> {
        let Some(slot) = wide else {
            return Ok(reg);
        };
        let tmp = self.alloc_temp(span)?;
        self.emit_get_wide_local(tmp, slot, span);
        Ok(tmp)
    }

    #[optimize(size)]
    pub(super) fn push_yield_cleanup(&mut self, cleanup: YieldCleanup) {
        let flags = self.ctx().flags;
        if flags & ChunkFlags::GENERATOR != 0 {
            self.ctx_mut().yield_cleanups.push(cleanup);
        }
    }

    #[optimize(size)]
    fn push_finalizer(&mut self, ctx: &mut Ctx, state: u8, value: u8, label: usize) {
        self.push_yield_cleanup(YieldCleanup::Finally {
            state,
            value,
            label,
        });
        ctx.finalizers.push(FinalizerFrame {
            state_reg: state,
            value_reg: value,
            finally_label: label,
            break_base: self.ctx().break_stack.len(),
            jumps: Vec::new(),
        });
    }

    #[optimize(size)]
    fn pop_finalizer(&mut self, ctx: &mut Ctx) -> Option<FinalizerFrame> {
        self.ctx_mut().yield_cleanups.pop();
        ctx.finalizers.pop()
    }

    #[optimize(size)]
    pub(super) fn emit_yield_with_cleanup(&mut self, op: ExtOp, dst: u8, src: u8, span: Span) -> R {
        if self.ctx().yield_cleanups.is_empty() {
            self.emit_ext(op, u16::from(dst), u32::from(src), span);
            return Ok(());
        }

        // Normal resumption jumps over the return path. An injected return uses
        // the source temporary so a suspended assignment never writes its target.
        let normal = self.new_label();
        self.emit_ext(op, u16::from(src) | YIELD_RETURN_PATH, u32::from(src), span);
        self.emit_jmp_label(normal, span);
        self.emit_yield_return(src, span)?;
        self.bind_label(normal);
        self.emit_mov(dst, src, span);
        Ok(())
    }

    #[optimize(size)]
    fn emit_yield_return(&mut self, src: u8, span: Span) -> R {
        for index in (0..self.ctx().yield_cleanups.len()).rev() {
            match self.ctx().yield_cleanups[index] {
                YieldCleanup::Iterator(iter) => self.emit_iter_close(&iter, span)?,
                YieldCleanup::Finally {
                    state,
                    value,
                    label,
                } => {
                    self.emit_mov(value, src, span);
                    self.emit_number(state, f64::from(STATE_RETURN), span)?;
                    self.emit_jmp_label(label, span);
                    return Ok(());
                }
            }
        }
        self.emit_abx(Opcode::Return, src, 0, span);
        Ok(())
    }

    #[optimize(size)]
    pub(crate) fn compile_statements(&mut self, stmts: &[StmtId]) -> Result<(), JsError> {
        let mut ctx = Ctx::default();
        let entries = collect_using_stmt_entries(self.arena, stmts);
        if entries.is_empty() {
            return self.compile_statements_with(stmts, &mut ctx);
        }
        let span = stmts
            .first()
            .map(|&stmt| self.arena.stmt(stmt).span)
            .unwrap_or_default();
        let enter = self.enter_using_scope(&mut ctx, &entries, span)?;
        let result = self.compile_statements_with(stmts, &mut ctx);
        if result.is_ok() {
            self.finish_using_scope(&mut ctx, enter, span)?;
        }
        result
    }

    #[optimize(size)]
    fn compile_statements_with(&mut self, stmts: &[StmtId], ctx: &mut Ctx) -> Result<(), JsError> {
        for &stmt in stmts {
            self.compile_stmt_with(stmt, ctx)?;
        }
        Ok(())
    }

    #[optimize(size)]
    fn enter_lexical_scope(
        &mut self,
        stmts: &[StmtId],
        decls: &mut crate::compiler::scope::LexDecls,
        span: Span,
    ) -> Result<BlockExit, JsError> {
        let start = self.ctx().locals_next as u8;
        let scope_idx = self.push_scope_frame(start);
        let eval_atom = self.atom_eval;
        analyze_lexicals(self.arena, stmts, decls, eval_atom);
        let mut resets: smallvec::SmallVec<[(u8, Option<u16>); 4]> = smallvec::SmallVec::new();
        for &decl in decls.iter() {
            let needs_tdz = decl.kind.is_lexical() && decl.kind != BindingKind::Function;
            let (reg, wide) = self.alloc_local_slot(span)?;
            let tdz = needs_tdz && decl.needs_tdz;
            self.bind_local_slot(decl.atom, decl.kind, reg, wide, decl.init_pos, tdz, false)?;
            if tdz {
                resets.push((reg, wide));
            }
        }
        for &(reg, wide) in resets.iter() {
            self.emit_reset_local(reg, wide, span)?;
        }
        for &stmt_id in stmts {
            let StmtKind::FunctionDecl { func } = &self.arena.stmt(stmt_id).kind else {
                continue;
            };
            let func = *func;
            let Some(atom) = self.arena.functions[func.0 as usize].name else {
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
        Ok(BlockExit {
            scope_idx,
            start_reg: start,
        })
    }

    #[optimize(size)]
    fn leave_lexical_scope(&mut self, exit: BlockExit, span: Span) {
        self.emit_scope_close_if_captured(exit.scope_idx, exit.start_reg, span);
        self.pop_scope_frame();
    }

    #[optimize(size)]
    #[inline(never)]
    fn compile_block_with(
        &mut self,
        body: Range,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        let stmts = arena.stmt_items(body);
        let using_entries = collect_using_stmt_entries(arena, stmts);
        let mut decls = collect_block_lexicals(arena, stmts);
        if decls.is_empty() && using_entries.is_empty() {
            return self.compile_statements_with(stmts, ctx);
        }
        let exit = self.enter_lexical_scope(stmts, &mut decls, span)?;
        let using_enter = if using_entries.is_empty() {
            None
        } else {
            Some(self.enter_using_scope(ctx, &using_entries, span)?)
        };
        let result = self.compile_statements_with(stmts, ctx);
        let result = match using_enter {
            Some(using_enter) if result.is_ok() => self.finish_using_scope(ctx, using_enter, span),
            _ => result,
        };
        let terminated = stmts
            .last()
            .is_some_and(|&stmt| stmt_terminates(self.arena, stmt));
        if terminated {
            self.pop_scope_frame();
        } else {
            self.leave_lexical_scope(exit, span);
        }
        result
    }

    #[optimize(size)]
    #[inline(never)]
    fn compile_stmt_with(&mut self, stmt_id: StmtId, ctx: &mut Ctx) -> Result<(), JsError> {
        if stmt_id.is_none() {
            return Ok(());
        }
        let _guard = crate::nesting::guard()?;
        let saved_locals = self.ctx().locals_next;
        let saved_wide = self.ctx().wide_locals_next;
        let result = self.compile_stmt_inner(stmt_id, ctx);
        self.restore_locals(saved_locals, saved_wide);
        result
    }

    #[inline(never)]
    #[optimize(size)]
    fn compile_stmt_inner(&mut self, stmt_id: StmtId, ctx: &mut Ctx) -> Result<(), JsError> {
        let node = self.arena.stmt(stmt_id);
        let span = node.span;
        self.reset_completion(ctx, &node.kind, span);
        match &node.kind {
            StmtKind::Block { body } => self.compile_block_with(*body, span, ctx),
            StmtKind::Empty => Ok(()),
            StmtKind::Expr { expr } => self.compile_expr_stmt_outlined(*expr, ctx),
            StmtKind::VarDecl { kind, decls } => self.compile_var_decl(*kind, *decls, span, ctx),
            StmtKind::If {
                test,
                consequent,
                alternate,
            } => self.compile_if(*test, *consequent, *alternate, span, ctx),
            StmtKind::While { .. } | StmtKind::DoWhile { .. } | StmtKind::For { .. } => {
                self.compile_loop_stmt_outlined(stmt_id, span, ctx)
            }
            StmtKind::Return { arg } => self.compile_return(*arg, span, ctx),
            _ => self.compile_cold_stmt(stmt_id, ctx),
        }
    }

    #[optimize(size)]
    #[inline(never)]
    fn compile_expr_stmt_outlined(&mut self, expr: ExprId, ctx: &Ctx) -> Result<(), JsError> {
        self.compile_expr_stmt(expr, ctx)
    }

    #[optimize(size)]
    #[inline(never)]
    fn compile_loop_stmt_outlined(
        &mut self,
        stmt_id: StmtId,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        self.compile_loop_stmt(stmt_id, &[], span, ctx)
    }

    #[optimize(size)]
    #[inline(never)]
    fn compile_cold_stmt(&mut self, stmt_id: StmtId, ctx: &mut Ctx) -> Result<(), JsError> {
        let node = self.arena.stmt(stmt_id);
        let span = node.span;
        match &node.kind {
            StmtKind::Debugger => {
                self.emit_ext(ExtOp::Debugger, 0, 0, span);
                Ok(())
            }
            StmtKind::ForIn { left, right, body } => {
                self.compile_for_in(left, *right, *body, &[], span, ctx)
            }
            StmtKind::ForOf {
                left,
                right,
                body,
                is_await,
            } => {
                let kind = if *is_await {
                    for_await::IterKind::Await
                } else {
                    for_await::IterKind::Sync
                };
                self.compile_for_head(kind, left, *right, *body, &[], span, ctx)
            }
            StmtKind::Switch {
                discriminant,
                cases,
            } => self.compile_switch_scoped(*discriminant, *cases, span, ctx),
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => self.compile_try(*block, handler.as_ref(), *finalizer, span, ctx),
            StmtKind::Throw { arg } => {
                let mark = self.temp_mark();
                let reg = self.alloc_temp(span)?;
                self.compile_expr_to(*arg, reg)?;
                self.emit_ext(ExtOp::Throw, reg as u16, 0, span);
                self.free_temps(mark);
                Ok(())
            }
            StmtKind::Break { label } => self.compile_break_continue(*label, false, span, ctx),
            StmtKind::Continue { label } => self.compile_break_continue(*label, true, span, ctx),
            StmtKind::With { object, body } => self.compile_with(*object, *body, span, ctx),
            StmtKind::Labeled { label, body } => self.compile_labeled(*label, *body, span, ctx),
            StmtKind::FunctionDecl { func } => self.emit_annex_b_function_update(*func, span),
            StmtKind::ClassDecl { class } => self.compile_class_decl(*class, span),
            _ => Ok(()),
        }
    }

    #[optimize(size)]
    #[inline(never)]
    fn compile_var_decl(
        &mut self,
        kind: VarKind,
        decls: Range,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        for decl in arena.declarators(decls) {
            let saved_locals = self.ctx().locals_next;
            let saved_wide = self.ctx().wide_locals_next;
            let (pat, init) = (decl.pat, decl.init);
            let result = if init.is_none() {
                if kind == VarKind::Let {
                    self.emit_uninitialized_let(pat)
                } else {
                    Ok(())
                }
            } else if kind.is_using() {
                self.emit_using_declaration(ctx, pat, init, span)
            } else {
                self.emit_decl_init(pat, init, kind, span)
            };
            self.restore_locals(saved_locals, saved_wide);
            result?;
        }
        Ok(())
    }

    #[optimize(size)]
    fn emit_uninitialized_let(&mut self, pat: PatId) -> Result<(), JsError> {
        let mut names = NameList::new();
        pattern_names(self.arena, pat, &mut names);
        for &(atom, name_span) in &names {
            let declared = self
                .local_binding(atom)
                .is_some_and(|binding| binding.kind == BindingKind::Let);
            if !declared {
                continue;
            }
            if let Resolved::Local { reg, .. } = self.resolve_name(atom)? {
                self.emit_undefined_local(reg, None, name_span)?;
                continue;
            }
            let mark = self.temp_mark();
            let tmp = self.alloc_temp(name_span)?;
            self.emit_undefined(tmp, name_span);
            let result = self.store_name(atom, tmp, name_span);
            self.free_temps(mark);
            result?;
        }
        Ok(())
    }

    #[optimize(size)]
    fn emit_decl_init(
        &mut self,
        pat: PatId,
        init: ExprId,
        kind: VarKind,
        span: Span,
    ) -> Result<(), JsError> {
        let node = self.arena.pat(pat);
        if let PatKind::Ident(atom) = node.kind {
            let name = self.is_anonymous_function_definition(init).then_some(atom);
            if let Resolved::Local { reg, needs_tdz, .. } = self.resolve_name(atom)? {
                // Code that runs before the initializer ends can read a `var`, or a `let` that
                // is named earlier, so those keep their old value until it does.
                if kind == VarKind::Var || needs_tdz {
                    return self.compile_local_store(init, reg, name, span);
                }
                return self.compile_named_initializer(init, reg, name, span);
            }
            let mark = self.temp_mark();
            let scope = self.find_target_scope(atom, span)?;
            let tmp = self.alloc_temp(span)?;
            self.compile_named_initializer(init, tmp, name, span)?;
            self.store_in_scope(atom, scope, tmp, span)?;
            self.free_temps(mark);
            return Ok(());
        }
        let mark = self.temp_mark();
        let tmp = self.alloc_temp(span)?;
        let result = self.compile_expr_to(init, tmp);
        if result.is_ok() {
            let init_span = self.arena.expr(init).span;
            self.bind_pattern_from_reg(pat, tmp, init_span)?;
        }
        self.free_temps(mark);
        result
    }

    #[optimize(size)]
    #[inline(never)]
    fn compile_if(
        &mut self,
        test: ExprId,
        consequent: StmtId,
        alternate: StmtId,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let mut test = test;
        let mut consequent = consequent;
        let mut alternate = alternate;
        let mut span = span;
        let mut pending_ends: Vec<usize> = Vec::new();
        loop {
            let else_label = self.new_label();
            let end_label = self.new_label();
            self.emit_branch_false(test, else_label, span)?;
            self.compile_if_branch(consequent, span, ctx)?;
            if alternate.is_none() {
                self.bind_label(else_label);
                break;
            }
            if !stmt_terminates(self.arena, consequent) {
                self.emit_jmp_label(end_label, span);
            }
            self.bind_label(else_label);
            let next = match &self.arena.stmt(alternate).kind {
                StmtKind::If {
                    test,
                    consequent,
                    alternate,
                } => Some((*test, *consequent, *alternate)),
                _ => None,
            };
            let Some((next_test, next_consequent, next_alternate)) = next else {
                self.compile_if_branch(alternate, span, ctx)?;
                self.bind_label(end_label);
                break;
            };
            let inner_span = self.arena.stmt(alternate).span;
            let inner_kind = StmtKind::If {
                test: next_test,
                consequent: next_consequent,
                alternate: next_alternate,
            };
            self.reset_completion(ctx, &inner_kind, inner_span);
            pending_ends.push(end_label);
            span = inner_span;
            test = next_test;
            consequent = next_consequent;
            alternate = next_alternate;
        }
        for pending in pending_ends.into_iter().rev() {
            self.bind_label(pending);
        }
        Ok(())
    }

    #[optimize(size)]
    fn compile_if_branch(&mut self, stmt: StmtId, span: Span, ctx: &mut Ctx) -> R {
        if !self.ctx().strict && matches!(self.arena.stmt(stmt).kind, StmtKind::FunctionDecl { .. })
        {
            return self.compile_implicit_block_function(stmt, span);
        }
        self.compile_stmt_with(stmt, ctx)
    }

    /// Starts a loop. Testing at the end saves a jump in every round, unless `jumps_anyway` says
    /// that the last instruction before the test includes one.
    #[optimize(size)]
    fn open_loop(
        &mut self,
        test: ExprId,
        jumps_anyway: bool,
        span: Span,
    ) -> Result<LoopHead, JsError> {
        let [start, test_label, end] = [(); 3].map(|()| self.new_label());
        // A closure in the test may exist while the body runs, and the code of the body depends on
        // what closures share with it. So the test has to come first then.
        let tests_last = crate::tuning::LOOP_AT_END
            && !test.is_none()
            && !jumps_anyway
            && (self.locals_are_private() || !self.makes_closures(test));
        let head = LoopHead {
            start,
            test: test_label,
            end,
            tests_last,
        };
        if tests_last {
            if self.constant_truth(test) != Some(true) {
                self.emit_jmp_label(head.test, span);
            }
            self.bind_label(head.start);
            return Ok(head);
        }
        self.bind_label(head.test);
        if !test.is_none() {
            self.emit_branch_false(test, head.end, span)?;
        }
        Ok(head)
    }

    #[optimize(size)]
    fn close_loop(&mut self, head: &LoopHead, test: ExprId, span: Span) -> R {
        if head.tests_last {
            self.bind_label(head.test);
            self.emit_loop_test(test, (head.start, head.end), span)?;
        } else {
            self.emit_jmp_label(head.test, span);
        }
        self.bind_label(head.end);
        Ok(())
    }

    /// Whether `update` ends in a step of a local, which one instruction does together with the
    /// jump that follows it.
    #[optimize(size)]
    fn steps_and_jumps(&mut self, update: ExprId) -> Result<bool, JsError> {
        if update.is_none() {
            return Ok(false);
        }
        let update = unwrap_paren(self.arena, update);
        let target = match self.arena.expr(update).kind {
            ExprKind::Update { arg, .. } => arg,
            ExprKind::Assign {
                op: AssignOp::Add,
                target,
                value,
            } if self.add_imm(BinaryOp::Add, value).is_some() => target,
            _ => return Ok(false),
        };
        let target = unwrap_paren(self.arena, target);
        Ok(self.writable_local(target)?.is_some())
    }

    #[allow(clippy::too_many_arguments)]
    #[optimize(size)]
    #[inline(never)]
    fn compile_for_stmt(
        &mut self,
        init: &ForInit,
        test: ExprId,
        update: ExprId,
        body: StmtId,
        labels: &[Atom],
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let lexical = match init {
            ForInit::Var(
                kind @ (VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing),
                decls,
            ) => Some((*kind, *decls)),
            _ => None,
        };
        let scope_exit = if let Some((kind, decls)) = lexical {
            let start = self.ctx().locals_next as u8;
            let scope_idx = self.push_scope_frame(start);
            let resets = self.declare_loop_lexicals(kind, decls, span)?;
            for &(reg, wide) in resets.iter() {
                self.emit_reset_local(reg, wide, span)?;
            }
            Some(BlockExit {
                scope_idx,
                start_reg: start,
            })
        } else {
            None
        };
        let per_iteration = scope_exit
            .as_ref()
            .map(|exit| (exit.scope_idx, exit.start_reg));
        let using_entries = match init {
            ForInit::Var(kind, decls) => collect_using_range_entries(self.arena, *kind, *decls),
            _ => Vec::new(),
        };
        let using_enter = if using_entries.is_empty() {
            None
        } else {
            Some(self.enter_using_scope(ctx, &using_entries, span)?)
        };
        let result =
            self.compile_for_rest(init, test, update, body, labels, span, ctx, per_iteration);
        let result = match using_enter {
            Some(using_enter) if result.is_ok() => self.finish_using_scope(ctx, using_enter, span),
            _ => result,
        };
        if let Some(exit) = scope_exit {
            self.leave_lexical_scope(exit, span);
        }
        result
    }

    #[optimize(size)]
    fn declare_loop_lexicals(
        &mut self,
        kind: VarKind,
        decls: Range,
        span: Span,
    ) -> Result<LoopResets, JsError> {
        let binding_kind = lexical_binding_kind(kind);
        let mut list: LexDecls = smallvec::SmallVec::new();
        let mut names = NameList::new();
        for decl in self.arena.declarators(decls) {
            let pat = decl.pat;
            let init_pos = if decl.init.is_none() {
                self.arena.pat(pat).span.end
            } else {
                self.arena.expr(decl.init).span.end
            };
            names.clear();
            pattern_names(self.arena, pat, &mut names);
            for &(atom, _) in &names {
                list.push(LexDecl {
                    atom,
                    kind: binding_kind,
                    init_pos,
                    needs_tdz: false,
                });
            }
        }
        analyze_for_decl_lexicals(self.arena, decls, &mut list, self.atom_eval);
        let mut resets = smallvec::SmallVec::new();
        for decl in list {
            let (reg, wide) = self.alloc_local_slot(span)?;
            self.bind_local_slot(
                decl.atom,
                decl.kind,
                reg,
                wide,
                decl.init_pos,
                decl.needs_tdz,
                false,
            )?;
            if decl.needs_tdz {
                resets.push((reg, wide));
            }
        }
        Ok(resets)
    }

    #[allow(clippy::too_many_arguments)]
    #[optimize(size)]
    #[inline(never)]
    fn compile_for_rest(
        &mut self,
        init: &ForInit,
        test: ExprId,
        update: ExprId,
        body: StmtId,
        labels: &[Atom],
        span: Span,
        ctx: &mut Ctx,
        per_iteration: Option<(usize, u8)>,
    ) -> Result<(), JsError> {
        match init {
            ForInit::Expr(expr) => self.emit_discard_expr(*expr)?,
            ForInit::Var(kind, decls) => self.compile_var_decl(*kind, *decls, span, ctx)?,
            ForInit::None => {}
        }
        if let Some((scope_idx, start_reg)) = per_iteration {
            self.emit_scope_close_if_captured(scope_idx, start_reg, span);
        }
        let update_label = self.new_label();
        let jumps_anyway = self.steps_and_jumps(update)?;
        let head = self.open_loop(test, jumps_anyway, span)?;
        self.push_loop_targets(labels, head.end, update_label);
        let result = self.compile_stmt_with(body, ctx);
        self.pop_loop_targets(labels);
        result?;
        let update_start = self.bind_label(update_label);
        let mut update_closed = false;
        if let Some((scope_idx, start_reg)) = per_iteration
            && self
                .ctx()
                .scopes
                .get(scope_idx)
                .is_some_and(|frame| frame.bindings.iter().any(|binding| binding.captured))
        {
            self.emit_scope_close_if_captured(scope_idx, start_reg, span);
            update_closed = true;
        }
        if !update.is_none() {
            self.emit_discard_expr(update)?;
        }
        if !update_closed
            && let Some((scope_idx, start_reg)) = per_iteration
            && let Some(frame) = self.ctx().scopes.get(scope_idx)
            && frame.bindings.iter().any(|binding| binding.captured)
        {
            let wide_start = frame.wide_start;
            self.insert_close_upvals_at(update_start, start_reg, wide_start, span);
        }
        self.close_loop(&head, test, span)
    }

    #[optimize(size)]
    #[inline(never)]
    fn compile_for_in(
        &mut self,
        left: &ForHead,
        right: ExprId,
        body: StmtId,
        labels: &[Atom],
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        // Annex B lets a sloppy `for (var a = 1 in object)` run its initializer once.
        if let &ForHead::Var(VarKind::Var, decls) = left {
            self.compile_var_decl(VarKind::Var, decls, span, ctx)?;
        }
        let needs_tdz_scope = if let Some((_, decls)) = lexical_for_head(left) {
            let mut names = NameList::new();
            for decl in self.arena.declarators(decls) {
                pattern_names(self.arena, decl.pat, &mut names);
            }
            let atoms: Vec<Atom> = names.iter().map(|&(atom, _)| atom).collect();
            expr_references_any(self.arena, right, &atoms, self.atom_eval)
        } else {
            false
        };
        let obj = if needs_tdz_scope {
            Some(self.alloc_hidden_local(span)?)
        } else {
            None
        };
        if let Some(reg) = obj {
            self.compile_for_rhs(left, right, reg, span)?;
        }
        let (scope_exit, resets) = self.enter_for_head_scope(left, span)?;
        let close = scope_exit
            .as_ref()
            .map(|exit| (exit.scope_idx, exit.start_reg));
        let result =
            self.compile_for_in_body(left, obj, right, body, labels, span, ctx, &resets, close);
        if let Some(exit) = scope_exit {
            self.leave_lexical_scope(exit, span);
        }
        result
    }

    #[optimize(size)]
    pub(super) fn enter_for_head_scope(
        &mut self,
        left: &ForHead,
        span: Span,
    ) -> Result<(Option<BlockExit>, LoopResets), JsError> {
        let Some((kind, decls)) = lexical_for_head(left) else {
            return Ok((None, LoopResets::new()));
        };
        let start = self.ctx().locals_next as u8;
        let scope_idx = self.push_scope_frame(start);
        let resets = self.declare_loop_lexicals(kind, decls, span)?;
        Ok((
            Some(BlockExit {
                scope_idx,
                start_reg: start,
            }),
            resets,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    #[optimize(size)]
    #[inline(never)]
    fn compile_for_in_body(
        &mut self,
        left: &ForHead,
        obj: Option<u8>,
        right: ExprId,
        body: StmtId,
        labels: &[Atom],
        span: Span,
        ctx: &mut Ctx,
        resets: &LoopResets,
        close: Option<(usize, u8)>,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let obj = match obj {
            Some(reg) => reg,
            None => {
                let reg = self.alloc_temp(span)?;
                self.compile_expr_to(right, reg)?;
                reg
            }
        };
        let iter = self.alloc_hidden_local(span)?;
        self.emit_ext(ExtOp::ForInStart, iter as u16, obj as u32, span);
        let loop_label = self.new_label();
        let cont_label = self.new_label();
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
        for &(reg, wide) in resets {
            self.emit_reset_local(reg, wide, span)?;
        }
        let assigned = match left {
            ForHead::Var(kind, decls) => {
                if let Some(decl) = self.arena.declarators(*decls).first() {
                    if kind.is_using() {
                        self.emit_using_head_binding(ctx, decl.pat, val, span)
                    } else {
                        self.bind_pattern_from_reg(decl.pat, val, span)
                    }
                } else {
                    Ok(())
                }
            }
            ForHead::Expr(expr) => self.assign_destructure_expr(*expr, val, span),
        };
        if assigned.is_ok() {
            self.push_loop_targets(labels, done, cont_label);
            let body_result = self.compile_stmt_with(body, ctx);
            self.pop_loop_targets(labels);
            if let Err(err) = body_result {
                self.free_temps(iter_mark);
                self.free_temps(mark);
                return Err(err);
            }
        }
        self.free_temps(iter_mark);
        assigned?;
        self.bind_label(cont_label);
        if let Some((scope_idx, start_reg)) = close {
            self.emit_scope_close_if_captured(scope_idx, start_reg, span);
        }
        self.emit_jmp_label(loop_label, span);
        self.bind_label(done);
        self.emit_ext(ExtOp::IterClose, iter as u16, 0, span);
        self.free_temps(mark);
        Ok(())
    }

    #[optimize(size)]
    #[inline(never)]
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
            self.store_name(atom, tmp, span)?;
        }
        self.free_temps(mark);
        result
    }
}
