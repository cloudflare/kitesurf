// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::vec::Vec;

use crate::atom::Atom;
use crate::compiler::bytecode::ChunkFlags;
use crate::compiler::emit::Compiler;
use crate::compiler::expr::unwrap_paren;
use crate::compiler::scope::BindingKind;
use crate::parser::PError as JsError;
use crate::parser::ast::visit::{AstVisitor, walk_expr, walk_pat, walk_stmt};
use crate::parser::ast::*;

#[derive(Default)]
struct TailLoopScan {
    candidates: Vec<(Atom, ExprId, bool)>,
    disqualified: Vec<Atom>,
    aborted: bool,
}

impl TailLoopScan {
    fn expr_stmt(&mut self, arena: &AstArena, expr: ExprId) {
        let expr = unwrap_paren(arena, expr);
        let ExprKind::Assign {
            op: AssignOp::Add,
            target,
            value,
        } = arena.expr(expr).kind
        else {
            self.visit_expr(arena, expr);
            return;
        };
        let target = unwrap_paren(arena, target);
        let value = unwrap_paren(arena, value);
        let ExprKind::Identifier(atom) = arena.expr(target).kind else {
            self.visit_expr(arena, expr);
            return;
        };
        if matches!(arena.expr(value).kind, ExprKind::Number(_)) {
            self.visit_expr(arena, expr);
            return;
        }
        self.candidates
            .push((atom, target, is_string_rhs(arena, value)));
        self.visit_expr(arena, value);
    }
}

impl AstVisitor for TailLoopScan {
    fn visit_stmt(&mut self, arena: &AstArena, id: StmtId) {
        if self.aborted || id.is_none() {
            return;
        }
        let Ok(_guard) = crate::nesting::guard() else {
            self.aborted = true;
            return;
        };
        match &arena.stmt(id).kind {
            StmtKind::Expr { expr } => self.expr_stmt(arena, *expr),
            StmtKind::Return { .. }
            | StmtKind::Try { .. }
            | StmtKind::With { .. }
            | StmtKind::FunctionDecl { .. }
            | StmtKind::ClassDecl { .. } => self.aborted = true,
            StmtKind::Break { label: Some(_) } | StmtKind::Continue { label: Some(_) } => {
                self.aborted = true;
            }
            _ => walk_stmt(self, arena, id),
        }
    }

    fn visit_expr(&mut self, arena: &AstArena, id: ExprId) {
        if self.aborted || id.is_none() {
            return;
        }
        let Ok(_guard) = crate::nesting::guard() else {
            self.aborted = true;
            return;
        };
        match arena.expr(id).kind {
            ExprKind::Identifier(atom) => self.disqualified.push(atom),
            ExprKind::Yield { .. }
            | ExprKind::Await { .. }
            | ExprKind::Function(_)
            | ExprKind::Arrow(_)
            | ExprKind::Class(_) => self.aborted = true,
            _ => walk_expr(self, arena, id),
        }
    }

    fn visit_pat(&mut self, arena: &AstArena, id: PatId) {
        if self.aborted || id.is_none() {
            return;
        }
        let Ok(_guard) = crate::nesting::guard() else {
            self.aborted = true;
            return;
        };
        match arena.pat(id).kind {
            PatKind::Ident(atom) => self.disqualified.push(atom),
            _ => walk_pat(self, arena, id),
        }
    }
}

fn is_string_expr(arena: &AstArena, expr: ExprId) -> bool {
    matches!(
        arena.expr(unwrap_paren(arena, expr)).kind,
        ExprKind::String(_) | ExprKind::Template { .. }
    )
}

fn is_string_rhs(arena: &AstArena, expr: ExprId) -> bool {
    if is_string_expr(arena, expr) {
        return true;
    }
    let ExprKind::Binary {
        op: BinaryOp::Add,
        left,
        right,
    } = arena.expr(unwrap_paren(arena, expr)).kind
    else {
        return false;
    };
    is_string_expr(arena, left) || is_string_expr(arena, right)
}

impl Compiler<'_> {
    pub(crate) fn note_local_string_init(&mut self, reg: u8, init: ExprId) {
        if init.is_none() {
            return;
        }
        let init = unwrap_paren(self.arena, init);
        let word = usize::from(reg >> 6);
        let bit = 1u64 << (reg & 63);
        match self.arena.expr(init).kind {
            ExprKind::String(_) | ExprKind::Template { .. } => {
                self.ctx_mut().string_inited_regs[word] |= bit;
            }
            ExprKind::Number(_)
            | ExprKind::Boolean(_)
            | ExprKind::Null
            | ExprKind::BigInt(_)
            | ExprKind::Array { .. }
            | ExprKind::ConstArray(_)
            | ExprKind::Object { .. } => {
                self.ctx_mut().string_inited_regs[word] &= !bit;
            }
            _ => {}
        }
    }

    fn arguments_object_used(&self) -> bool {
        self.ctx().flags & ChunkFlags::NEEDS_ARGUMENTS != 0
            || self.ctx().arguments_length_reg.is_some()
            || self.ctx().kept_arguments != 0
    }

    pub(crate) fn find_tail_append_local(
        &mut self,
        test: ExprId,
        update: ExprId,
        body: StmtId,
        has_completion: bool,
    ) -> Result<Option<u8>, JsError> {
        if has_completion
            || !self.locals_are_private()
            || !self.ctx().dynamic_scopes.is_empty()
            || (self.ctx().flags & (ChunkFlags::GENERATOR | ChunkFlags::ASYNC)) != 0
            || self.ctx().tail_append_reg.is_some()
        {
            return Ok(None);
        }
        let mut scan = TailLoopScan::default();
        if !test.is_none() {
            scan.visit_expr(self.arena, test);
        }
        if !update.is_none() && !scan.aborted {
            scan.visit_expr(self.arena, update);
        }
        if !body.is_none() && !scan.aborted {
            scan.visit_stmt(self.arena, body);
        }
        if scan.aborted {
            return Ok(None);
        }
        for &(atom, target_expr, has_str_rhs) in &scan.candidates {
            if scan.disqualified.contains(&atom) {
                continue;
            }
            let Some(binding) = self.local_binding(atom) else {
                continue;
            };
            if binding.captured {
                continue;
            }
            if binding.kind == BindingKind::Param && self.arguments_object_used() {
                continue;
            }
            let Some(reg) = self.writable_local(target_expr)? else {
                continue;
            };
            let inited_str =
                (self.ctx().string_inited_regs[usize::from(reg >> 6)] >> (reg & 63)) & 1 != 0;
            if inited_str || has_str_rhs {
                return Ok(Some(reg));
            }
        }
        Ok(None)
    }
}
