// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Finds the clause of a `switch`. A comparison and its jump are one instruction, and a constant
//! that is part of it needs no register.

use crate::compiler::emit::Compiler;
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::{ExprId, ExprKind, Range};

impl Compiler<'_> {
    /// Whether every test is a constant, so that no test can change the value they compare with.
    /// A test that is missing marks the default clause.
    pub(super) fn has_constant_cases(&mut self, cases: Range) -> bool {
        let arena = self.arena;
        arena.cases(cases).iter().all(|case| {
            case.test.is_none()
                || matches!(arena.expr(case.test).kind, ExprKind::String(_))
                || self.const_expr_value(case.test).is_some()
        })
    }

    /// Jumps to the label of the first case that equals `subject`, or else to `other`.
    pub(super) fn emit_case_tests(
        &mut self,
        subject: u8,
        cases: &[(ExprId, Range)],
        labels: &[usize],
        other: usize,
        span: Span,
    ) -> Result<(), JsError> {
        for (&(test, _), &label) in cases.iter().zip(labels) {
            if !test.is_none() {
                self.emit_case_jump(subject, test, label, span)?;
            }
        }
        self.emit_jmp_label(other, span);
        Ok(())
    }
}
