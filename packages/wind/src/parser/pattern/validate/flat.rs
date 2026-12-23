// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Looks for early errors in the lists that hold the tree, which costs far less than a walk.
//! An error found here only starts the walk, because that reports the first one in the source.

use smallvec::SmallVec;

use super::{ScopeKind, Validator, check_scope_list};
use crate::parser::PError as JsError;
use crate::parser::ast::{
    ClassElementAst, ForHead, ForInit, FunctionAst, Range, Stmt, StmtId, StmtKind,
};

impl Validator<'_> {
    pub(super) fn check_lists(&self) -> Result<(), JsError> {
        for func in &self.arena.functions {
            self.check_function_scope(func)?;
        }
        for stmt in &self.arena.stmts {
            self.check_statement_scope(stmt)?;
        }
        for elem in &self.arena.class_elem_list {
            if let ClassElementAst::StaticBlock { body, .. } = elem {
                let stmts = self.arena.stmt_items(*body);
                let kind = ScopeKind::TopLevel;
                check_scope_list(self.arena, self.atoms, stmts, Range::EMPTY, &[], true, kind)?;
            }
        }
        Ok(())
    }

    fn check_function_scope(&self, func: &FunctionAst) -> Result<(), JsError> {
        let stmts = self.arena.stmt_items(func.body);
        let kind = ScopeKind::TopLevel;
        let (params, strict) = (func.params, func.strict);
        check_scope_list(self.arena, self.atoms, stmts, params, &[], strict, kind)
    }

    /// Which code is strict is only known while walking. Assuming that all of it is can report a
    /// block with two functions of one name by mistake.
    fn check_block_scope(&self, stmts: &[StmtId]) -> Result<(), JsError> {
        let kind = ScopeKind::Block;
        check_scope_list(self.arena, self.atoms, stmts, Range::EMPTY, &[], true, kind)
    }

    fn check_statement_scope(&self, stmt: &Stmt) -> Result<(), JsError> {
        match &stmt.kind {
            StmtKind::Block { body } => self.check_block_scope(self.arena.stmt_items(*body)),
            StmtKind::For { init, body, .. } => {
                if let ForInit::Var(kind, decls) = init {
                    self.check_head_conflicts(*kind, *decls, *body)?;
                }
                Ok(())
            }
            StmtKind::ForIn { left, body, .. } | StmtKind::ForOf { left, body, .. } => {
                if let ForHead::Var(kind, decls) = left {
                    self.check_head_conflicts(*kind, *decls, *body)?;
                }
                Ok(())
            }
            StmtKind::Switch { cases, .. } => {
                let mut all: SmallVec<[StmtId; 16]> = SmallVec::new();
                for case in self.arena.cases(*cases) {
                    all.extend_from_slice(self.arena.stmt_items(case.consequent));
                }
                self.check_block_scope(&all)
            }
            StmtKind::Try {
                handler: Some(clause),
                ..
            } => {
                let names = self.catch_names(clause.param)?;
                self.check_catch_body(clause.param, &names, clause.body)
            }
            _ => Ok(()),
        }
    }
}
