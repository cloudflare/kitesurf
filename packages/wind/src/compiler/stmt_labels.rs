// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Labeled statement lowering.

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::emit::Compiler;
use crate::error::Span;
use crate::parser::ast::{StmtId, StmtKind};

use super::{Ctx, R, is_iteration_stmt};

impl<'a> Compiler<'a> {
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

    fn compile_labeled_loop(
        &mut self,
        labels: &[Atom],
        body: StmtId,
        span: Span,
        ctx: &mut Ctx,
    ) -> R {
        let node = self.arena.stmt(body);
        match &node.kind {
            StmtKind::While { test, body } => {
                self.compile_while(*test, *body, labels, node.span, ctx)
            }
            StmtKind::DoWhile { body, test } => {
                self.compile_do_while(*body, *test, labels, node.span, ctx)
            }
            StmtKind::For {
                init,
                test,
                update,
                body,
            } => self.compile_for_stmt(init, *test, *update, *body, labels, node.span, ctx),
            StmtKind::ForIn { left, right, body } => {
                self.compile_for_in(left, *right, *body, labels, node.span, ctx)
            }
            StmtKind::ForOf {
                left,
                right,
                body,
                is_await,
            } => {
                if *is_await {
                    self.compile_for_await(left, *right, *body, labels, node.span, ctx)
                } else {
                    self.compile_for_of(left, *right, *body, labels, node.span, ctx)
                }
            }
            _ => Ok(()),
        }
        .map_err(|err| err.with_span(span))
    }
}
