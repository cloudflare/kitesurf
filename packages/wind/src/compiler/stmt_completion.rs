// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Completion values of script and eval code, collected in one register while the statements
//! whose value is observable run; function bodies never pay for it.

use super::Ctx;
use crate::compiler::bytecode::Opcode;
use crate::compiler::emit::Compiler;
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::*;

// Statements whose result is UpdateEmpty(C, undefined) start from undefined, so an empty
// break or continue inside them yields undefined instead of an earlier statement's value.
fn resets_completion(arena: &AstArena, kind: &StmtKind) -> bool {
    match kind {
        StmtKind::If { .. }
        | StmtKind::While { .. }
        | StmtKind::DoWhile { .. }
        | StmtKind::For { .. }
        | StmtKind::ForIn { .. }
        | StmtKind::ForOf { .. }
        | StmtKind::Switch { .. }
        | StmtKind::Try { .. }
        | StmtKind::With { .. } => true,
        StmtKind::Labeled { body, .. } => matches!(
            arena.stmt(*body).kind,
            StmtKind::While { .. }
                | StmtKind::DoWhile { .. }
                | StmtKind::For { .. }
                | StmtKind::ForIn { .. }
                | StmtKind::ForOf { .. }
        ),
        _ => false,
    }
}

impl Compiler<'_> {
    /// Compiles top-level script or eval statements and returns their completion value,
    /// running `after` once each statement other than a trailing expression is compiled.
    pub(crate) fn compile_completion_body(
        &mut self,
        stmts: &[StmtId],
        mut after: impl FnMut(&mut Self, StmtId) -> Result<(), JsError>,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        if let Some((&last, leading)) = stmts.split_last()
            && let StmtKind::Expr { expr } = arena.stmt(last).kind
        {
            for &stmt in leading {
                self.compile_stmt(stmt)?;
                after(self, stmt)?;
            }
            let span = arena.stmt(last).span;
            let mark = self.temp_mark();
            let dst = self.alloc_temp(span)?;
            self.compile_expr_to(expr, dst)?;
            self.emit_abx(Opcode::Return, dst, 0, span);
            self.free_temps(mark);
            return Ok(());
        }
        let span = Span::default();
        let reg = self.alloc_hidden_local(span)?;
        self.emit_undefined(reg, span);
        let first = stmts
            .iter()
            .rposition(|&stmt| {
                let kind = &arena.stmt(stmt).kind;
                matches!(kind, StmtKind::Expr { .. }) || resets_completion(arena, kind)
            })
            .unwrap_or(0);
        for (index, &stmt) in stmts.iter().enumerate() {
            let mut ctx = Ctx {
                completion: (index >= first).then_some(reg),
                ..Ctx::default()
            };
            self.compile_stmt_with(stmt, &mut ctx)?;
            after(self, stmt)?;
        }
        self.emit_abx(Opcode::Return, reg, 0, span);
        Ok(())
    }

    pub(super) fn compile_expr_stmt(&mut self, expr: ExprId, ctx: &Ctx) -> Result<(), JsError> {
        match ctx.completion {
            Some(reg) => self.compile_expr_to(expr, reg),
            None => self.emit_discard_expr(expr),
        }
    }

    pub(super) fn reset_completion(&mut self, ctx: &Ctx, kind: &StmtKind, span: Span) {
        if ctx.completion.is_some() && resets_completion(self.arena, kind) {
            self.clear_completion(ctx, span);
        }
    }

    pub(super) fn clear_completion(&mut self, ctx: &Ctx, span: Span) {
        if let Some(reg) = ctx.completion {
            self.emit_undefined(reg, span);
        }
    }

    // A finally block that completes normally keeps the try or catch value; one that breaks
    // out keeps its own value, which starts from undefined.
    pub(super) fn enter_finally_completion(
        &mut self,
        ctx: &Ctx,
        span: Span,
    ) -> Result<Option<u8>, JsError> {
        let Some(reg) = ctx.completion else {
            return Ok(None);
        };
        let saved = self.alloc_hidden_local(span)?;
        self.emit_mov(saved, reg, span);
        self.emit_undefined(reg, span);
        Ok(Some(saved))
    }

    pub(super) fn leave_finally_completion(&mut self, ctx: &Ctx, saved: Option<u8>, span: Span) {
        if let (Some(reg), Some(saved)) = (ctx.completion, saved) {
            self.emit_mov(reg, saved, span);
        }
    }
}
