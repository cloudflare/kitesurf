// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Decides when a left operand must be copied before the right side is evaluated.

use crate::atom::Atom;
use crate::compiler::emit::Compiler;
use crate::compiler::expr::unwrap_paren;
use crate::compiler::scope::Resolved;
use crate::parser::PError as JsError;
use crate::parser::ast::{AstArena, BinaryOp, ExprId, ExprKind, MemberProp};

impl Compiler<'_> {
    /// Whether evaluating `right` can change the local that `left` names. Any code that runs,
    /// even a getter or `valueOf`, can assign a local that a closure has captured.
    pub(crate) fn may_change_local(
        &mut self,
        left: ExprId,
        right: ExprId,
    ) -> Result<bool, JsError> {
        let Some(atom) = named_result(self.arena, left) else {
            return Ok(false);
        };
        let shared = !self.local_is_private(atom);
        if shared && self.local_binding(atom).is_some_and(|b| b.captured) {
            return Ok(self.const_expr_value(right).is_none() && !self.is_inert(right)?);
        }
        may_assign(self.arena, right, atom, shared)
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

/// The local whose register can stand for the value of `expr`, because the value was just
/// assigned to it or is the same.
fn named_result(arena: &AstArena, expr: ExprId) -> Option<Atom> {
    let mut expr = unwrap_paren(arena, expr);
    if let ExprKind::Binary {
        op: BinaryOp::BitOr,
        left,
        ..
    } = arena.expr(expr).kind
    {
        expr = unwrap_paren(arena, left);
    }
    let target = match arena.expr(expr).kind {
        ExprKind::Update {
            prefix: true, arg, ..
        } => arg,
        ExprKind::Assign { target, .. } => target,
        _ => expr,
    };
    match arena.expr(unwrap_paren(arena, target)).kind {
        ExprKind::Identifier(atom) => Some(atom),
        _ => None,
    }
}

/// Whether `expr` may assign the local `name`, directly or through a call. A closure over the
/// local can be created after this code is compiled, so a call counts for every `shared` local.
#[optimize(size)]
fn may_assign(arena: &AstArena, expr: ExprId, name: Atom, shared: bool) -> Result<bool, JsError> {
    if expr.is_none() {
        return Ok(false);
    }
    let _guard = crate::nesting::guard()?;
    let mut pending: Vec<ExprId> = vec![expr];
    while let Some(expr) = pending.pop() {
        if expr.is_none() {
            continue;
        }
        match &arena.expr(expr).kind {
            ExprKind::Assign { target, value, .. } => {
                if assigns(arena, *target, name, shared)? {
                    return Ok(true);
                }
                pending.push(*value);
            }
            ExprKind::Update { arg, .. } => {
                if assigns(arena, *arg, name, shared)? {
                    return Ok(true);
                }
            }
            ExprKind::Call { callee, args, .. } | ExprKind::New { callee, args } if !shared => {
                pending.push(*callee);
                pending.extend(arena.expr_items(*args).iter().copied());
            }
            ExprKind::Spread { arg } if !shared => pending.push(*arg),
            ExprKind::Member {
                object, property, ..
            } => {
                pending.push(*object);
                if let MemberProp::Expr(key) = property {
                    pending.push(*key);
                }
            }
            ExprKind::Binary { left, right, .. } | ExprKind::Logical { left, right, .. } => {
                pending.push(*left);
                pending.push(*right);
            }
            ExprKind::Unary { arg, .. } | ExprKind::Paren { inner: arg } => pending.push(*arg),
            ExprKind::Conditional {
                test,
                consequent,
                alternate,
            } => {
                pending.push(*test);
                pending.push(*consequent);
                pending.push(*alternate);
            }
            ExprKind::Sequence { items } => {
                pending.extend(arena.expr_items(*items).iter().copied());
            }
            ExprKind::Identifier(_)
            | ExprKind::Number(_)
            | ExprKind::String(_)
            | ExprKind::Boolean(_)
            | ExprKind::Null
            | ExprKind::This
            | ExprKind::BigInt(_)
            | ExprKind::RegExp { .. }
            | ExprKind::Function(_)
            | ExprKind::Arrow(_) => {}
            _ => return Ok(true),
        }
    }
    Ok(false)
}

fn assigns(arena: &AstArena, target: ExprId, name: Atom, shared: bool) -> Result<bool, JsError> {
    let target = unwrap_paren(arena, target);
    match arena.expr(target).kind {
        ExprKind::Identifier(atom) => Ok(atom == name),
        _ => may_assign(arena, target, name, shared),
    }
}
