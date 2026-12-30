// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Labeled statement lowering.

use alloc::vec::Vec;

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::ExtOp;
use crate::compiler::emit::Compiler;
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::{ExprId, ExprKind, StmtId, StmtKind};

use super::for_await::IterKind;
use super::{Ctx, R, is_iteration_stmt};

impl<'a> Compiler<'a> {
    #[inline(never)]
    #[optimize(size)]
    pub(super) fn compile_labeled(
        &mut self,
        label: Atom,
        body: StmtId,
        span: Span,
        ctx: &mut Ctx,
    ) -> R {
        let mut labels: SmallVec<[Atom; 8]> = SmallVec::new();
        labels.push(label);
        let mut target = body;
        while let StmtKind::Labeled {
            label: inner,
            body: inner_body,
        } = &self.arena.stmt(target).kind
        {
            labels.push(*inner);
            target = *inner_body;
        }
        if is_iteration_stmt(&self.arena.stmt(target).kind) {
            return self.compile_labeled_loop(&labels, target, span, ctx);
        }
        let mut ends = Vec::with_capacity(labels.len());
        for &name in &labels {
            let end = self.new_label();
            self.push_break_target(Some(name), end, usize::MAX);
            ends.push(end);
        }
        let result = self.compile_stmt_with(target, ctx);
        for _ in 0..labels.len() {
            self.pop_break_target();
        }
        result?;
        for end in ends.into_iter().rev() {
            self.bind_label(end);
        }
        Ok(())
    }

    fn compile_labeled_loop(
        &mut self,
        labels: &[Atom],
        body: StmtId,
        span: Span,
        ctx: &mut Ctx,
    ) -> R {
        let node_span = self.arena.stmt(body).span;
        self.compile_loop_stmt(body, labels, node_span, ctx)
            .map_err(|err| err.with_span(span))
    }

    #[inline(never)]
    #[optimize(size)]
    pub(super) fn compile_loop_stmt(
        &mut self,
        stmt: StmtId,
        labels: &[Atom],
        span: Span,
        ctx: &mut Ctx,
    ) -> R {
        let node = self.arena.stmt(stmt);
        match &node.kind {
            StmtKind::While { test, body } => {
                let (test, body) = (*test, *body);
                let tail_reg = self.find_tail_append_local(
                    test,
                    ExprId::NONE,
                    body,
                    ctx.completion.is_some(),
                )?;
                let head = self.open_loop(test, false, span)?;
                self.push_loop_targets(labels, head.end, head.test);
                let saved_tail = self.ctx().tail_append_reg;
                if tail_reg.is_some() {
                    self.ctx_mut().tail_append_reg = tail_reg;
                }
                let result = self.compile_stmt_with(body, ctx);
                self.ctx_mut().tail_append_reg = saved_tail;
                self.pop_loop_targets(labels);
                result?;
                self.close_loop(&head, test, span)?;
                if tail_reg.is_some() {
                    self.emit_ext(ExtOp::SealTail, 0, 0, span);
                }
                Ok(())
            }
            StmtKind::DoWhile { body, test } => {
                let (body, test) = (*body, *test);
                let tail_reg = self.find_tail_append_local(
                    test,
                    ExprId::NONE,
                    body,
                    ctx.completion.is_some(),
                )?;
                let start = self.new_label();
                let cont = self.new_label();
                let end = self.new_label();
                self.bind_label(start);
                self.push_loop_targets(labels, end, cont);
                let saved_tail = self.ctx().tail_append_reg;
                if tail_reg.is_some() {
                    self.ctx_mut().tail_append_reg = tail_reg;
                }
                let result = self.compile_stmt_with(body, ctx);
                self.ctx_mut().tail_append_reg = saved_tail;
                self.pop_loop_targets(labels);
                result?;
                self.bind_label(cont);
                self.emit_loop_test(test, (start, end), span)?;
                self.bind_label(end);
                if tail_reg.is_some() {
                    self.emit_ext(ExtOp::SealTail, 0, 0, span);
                }
                Ok(())
            }
            StmtKind::For {
                init,
                test,
                update,
                body,
            } => self.compile_for_stmt(init, *test, *update, *body, labels, span, ctx),
            StmtKind::ForIn { left, right, body } => {
                self.compile_for_in(left, *right, *body, labels, span, ctx)
            }
            StmtKind::ForOf {
                left,
                right,
                body,
                is_await,
            } => {
                let kind = if *is_await {
                    IterKind::Await
                } else {
                    IterKind::Sync
                };
                self.compile_for_head(kind, left, *right, *body, labels, span, ctx)
            }
            _ => Ok(()),
        }
    }
    pub(super) fn is_pure_nullish(&mut self, expr: ExprId) -> Result<bool, JsError> {
        let inner = crate::compiler::expr::unwrap_paren(self.arena, expr);
        match &self.arena.expr(inner).kind {
            ExprKind::Null => Ok(true),
            ExprKind::Identifier(atom) => self.is_global_undefined(*atom),
            _ => Ok(matches!(
                self.fold_expr(inner),
                Some(
                    crate::compiler::const_fold::Folded::Null
                        | crate::compiler::const_fold::Folded::Undefined
                )
            )),
        }
    }
}
