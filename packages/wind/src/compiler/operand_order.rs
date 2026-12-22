// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Decides when a left operand must be copied before the right side is evaluated.

use crate::atom::Atom;
use crate::compiler::emit::Compiler;
use crate::compiler::expr::unwrap_paren;
use crate::compiler::scope::Resolved;
use crate::parser::PError as JsError;
use crate::parser::ast::{AstArena, ExprId, ExprKind, MemberProp};

impl Compiler<'_> {
    /// Whether evaluating `right` can change the local that `left` names. Any code that runs,
    /// even a getter or `valueOf`, can assign a local that a closure has captured.
    pub(crate) fn may_change_local(
        &mut self,
        left: ExprId,
        right: ExprId,
    ) -> Result<bool, JsError> {
        let ExprKind::Identifier(atom) = self.arena.expr(unwrap_paren(self.arena, left)).kind
        else {
            return Ok(false);
        };
        if self.local_binding(atom).is_some_and(|b| b.captured) {
            return Ok(self.const_expr_value(right).is_none() && !self.is_inert(right)?);
        }
        Ok(may_assign(self.arena, right, atom))
    }

    /// Whether evaluating `value` runs no user code and cannot throw: a global or `with` name may
    /// run a getter, and a `let` or `this` may not be initialized yet.
    pub(crate) fn is_inert(&mut self, value: ExprId) -> Result<bool, JsError> {
        Ok(
            match self.arena.expr(unwrap_paren(self.arena, value)).kind {
                ExprKind::Identifier(atom) => match self.resolve_name(atom)? {
                    Resolved::Global | Resolved::Dynamic { .. } => false,
                    Resolved::Local { needs_tdz, .. }
                    | Resolved::WideLocal { needs_tdz, .. }
                    | Resolved::Upval { needs_tdz, .. } => !needs_tdz,
                },
                ExprKind::This => !self.ctx().checks_uninitialized_this,
                ExprKind::Number(_)
                | ExprKind::String(_)
                | ExprKind::Boolean(_)
                | ExprKind::Null
                | ExprKind::BigInt(_)
                | ExprKind::RegExp { .. }
                | ExprKind::Function(_)
                | ExprKind::Arrow(_) => true,
                _ => false,
            },
        )
    }
}

/// Whether `expr` may assign the local `name`, directly or through a call. A closure over the
/// local can be created after this code is compiled, so a call counts for every local.
fn may_assign(arena: &AstArena, expr: ExprId, name: Atom) -> bool {
    if expr.is_none() {
        return false;
    }
    let sub = |expr: ExprId| may_assign(arena, expr, name);
    match &arena.expr(expr).kind {
        ExprKind::Assign { target, value, .. } => assigns(arena, *target, name) || sub(*value),
        ExprKind::Update { arg, .. } => assigns(arena, *arg, name),
        ExprKind::Member {
            object, property, ..
        } => sub(*object) || matches!(property, MemberProp::Expr(key) if sub(*key)),
        ExprKind::Binary { left, right, .. } | ExprKind::Logical { left, right, .. } => {
            sub(*left) || sub(*right)
        }
        ExprKind::Unary { arg, .. } => sub(*arg),
        ExprKind::Paren { inner } => sub(*inner),
        ExprKind::Conditional {
            test,
            consequent,
            alternate,
        } => sub(*test) || sub(*consequent) || sub(*alternate),
        ExprKind::Sequence { items } => arena.expr_items(*items).iter().any(|&item| sub(item)),
        ExprKind::Identifier(_)
        | ExprKind::Number(_)
        | ExprKind::String(_)
        | ExprKind::Boolean(_)
        | ExprKind::Null
        | ExprKind::This
        | ExprKind::BigInt(_)
        | ExprKind::RegExp { .. }
        | ExprKind::Function(_)
        | ExprKind::Arrow(_) => false,
        _ => true,
    }
}

fn assigns(arena: &AstArena, target: ExprId, name: Atom) -> bool {
    let target = unwrap_paren(arena, target);
    match arena.expr(target).kind {
        ExprKind::Identifier(atom) => atom == name,
        _ => may_assign(arena, target, name),
    }
}
