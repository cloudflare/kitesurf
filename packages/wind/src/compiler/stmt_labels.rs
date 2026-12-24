// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Labeled statement lowering.

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::emit::Compiler;
use crate::error::Span;
use crate::parser::ast::{ExprId, ForHead, StmtId, StmtKind};

use super::for_await::IterKind;
use super::{Ctx, R, is_iteration_stmt};

impl<'a> Compiler<'a> {
    #[optimize(size)]
    #[inline(never)]
    pub(super) fn compile_labeled(
        &mut self,
        label: Atom,
        body: StmtId,
        span: Span,
        ctx: &mut Ctx,
    ) -> R {
        let mut labels: SmallVec<[Atom; 4]> = SmallVec::new();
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

    #[optimize(size)]
    #[inline(never)]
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
                let head = self.open_loop(test, false, span)?;
                self.compile_loop_body(body, labels, head.end, head.test, ctx)?;
                self.close_loop(&head, test, span)
            }
            StmtKind::DoWhile { body, test } => {
                self.compile_do_while(*body, *test, labels, span, ctx)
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
            } => self.compile_for_of(left, *right, *body, *is_await, labels, span, ctx),
            _ => Ok(()),
        }
    }

    #[inline(always)]
    fn compile_loop_body(
        &mut self,
        body: StmtId,
        labels: &[Atom],
        brk: usize,
        cont: usize,
        ctx: &mut Ctx,
    ) -> R {
        self.push_loop_targets(labels, brk, cont);
        let result = self.compile_stmt_with(body, ctx);
        self.pop_loop_targets(labels);
        result
    }

    #[optimize(size)]
    #[inline(never)]
    fn compile_do_while(
        &mut self,
        body: StmtId,
        test: ExprId,
        labels: &[Atom],
        span: Span,
        ctx: &mut Ctx,
    ) -> R {
        let start = self.new_label();
        let cont = self.new_label();
        let end = self.new_label();
        self.bind_label(start);
        self.compile_loop_body(body, labels, end, cont, ctx)?;
        self.bind_label(cont);
        self.emit_loop_test(test, (start, end), span)?;
        self.bind_label(end);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    #[optimize(size)]
    #[inline(never)]
    fn compile_for_of(
        &mut self,
        left: &ForHead,
        right: ExprId,
        body: StmtId,
        is_await: bool,
        labels: &[Atom],
        span: Span,
        ctx: &mut Ctx,
    ) -> R {
        let kind = if is_await {
            IterKind::Await
        } else {
            IterKind::Sync
        };
        self.compile_for_head(kind, left, right, body, labels, span, ctx)
    }
}
