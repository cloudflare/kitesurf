// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Decides when a left operand must be copied before the right side is evaluated.

use smallvec::SmallVec;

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
        let node = self.arena.expr(unwrap_paren(self.arena, value));
        Ok(match node.kind {
            ExprKind::Identifier(atom) => match self.resolve_name(atom)? {
                Resolved::Global => self.atoms.resolve(atom) == Some("undefined"),
                Resolved::Dynamic { .. } => false,
                Resolved::Local {
                    init_pos,
                    needs_tdz,
                    ..
                }
                | Resolved::WideLocal {
                    init_pos,
                    needs_tdz,
                    ..
                }
                | Resolved::Upval {
                    init_pos,
                    needs_tdz,
                    ..
                } => !(needs_tdz && node.span.start < init_pos),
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
            // ConstArray stays non-inert so method calls with constant array args avoid
            // CallMethodIc's uncached callee lookup when a built-in shortcut falls back.
            _ => false,
        })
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
    let mut pending: SmallVec<[ExprId; 8]> = SmallVec::new();
    let mut cur = expr;
    loop {
        match &arena.expr(cur).kind {
            ExprKind::Assign { target, value, .. } => {
                if assigns(arena, *target, name, shared)? {
                    return Ok(true);
                }
                if !value.is_none() {
                    cur = *value;
                    continue;
                }
            }
            ExprKind::Update { arg, .. } => {
                if assigns(arena, *arg, name, shared)? {
                    return Ok(true);
                }
            }
            ExprKind::Call { callee, args, .. } | ExprKind::New { callee, args } if !shared => {
                pending.extend_from_slice(arena.expr_items(*args));
                if !callee.is_none() {
                    cur = *callee;
                    continue;
                }
            }
            ExprKind::Spread { arg } if !shared => {
                if !arg.is_none() {
                    cur = *arg;
                    continue;
                }
            }
            ExprKind::Member {
                object, property, ..
            } => {
                if let MemberProp::Expr(key) = property
                    && !key.is_none()
                {
                    pending.push(*key);
                }
                if !object.is_none() {
                    cur = *object;
                    continue;
                }
            }
            ExprKind::Binary { left, right, .. } | ExprKind::Logical { left, right, .. } => {
                if !right.is_none() {
                    pending.push(*right);
                }
                if !left.is_none() {
                    cur = *left;
                    continue;
                }
            }
            ExprKind::Unary { arg, .. } | ExprKind::Paren { inner: arg } => {
                if !arg.is_none() {
                    cur = *arg;
                    continue;
                }
            }
            ExprKind::Conditional {
                test,
                consequent,
                alternate,
            } => {
                if !alternate.is_none() {
                    pending.push(*alternate);
                }
                if !consequent.is_none() {
                    pending.push(*consequent);
                }
                if !test.is_none() {
                    cur = *test;
                    continue;
                }
            }
            ExprKind::Sequence { items } => {
                pending.extend_from_slice(arena.expr_items(*items));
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
        loop {
            match pending.pop() {
                Some(next) if !next.is_none() => {
                    cur = next;
                    break;
                }
                Some(_) => {}
                None => return Ok(false),
            }
        }
    }
}

fn assigns(arena: &AstArena, target: ExprId, name: Atom, shared: bool) -> Result<bool, JsError> {
    let target = unwrap_paren(arena, target);
    match arena.expr(target).kind {
        ExprKind::Identifier(atom) => Ok(atom == name),
        _ => may_assign(arena, target, name, shared),
    }
}
