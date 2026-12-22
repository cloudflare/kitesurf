// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Decides when a left operand must be copied before the right side is evaluated.

use crate::atom::Atom;
use crate::compiler::emit::Compiler;
use crate::compiler::expr::{TargetUse, unwrap_paren};
use crate::compiler::scope::Resolved;
use crate::parser::PError as JsError;
use crate::parser::ast::*;

impl Compiler<'_> {
    /// Whether evaluating `right` can change the local that `left` names. Any code that runs,
    /// even a getter or `valueOf`, can assign a local that an inner function assigns.
    pub(crate) fn may_change_local(
        &mut self,
        left: ExprId,
        right: ExprId,
    ) -> Result<bool, JsError> {
        let Some(atom) = named_result(self.arena, left).filter(|_| !right.is_none()) else {
            return Ok(false);
        };
        if self.knows_other_users() {
            if self.const_expr_value(right).is_some() || self.is_inert(right)? {
                return Ok(false);
            }
            return Ok(may_assign(self.arena, right, atom, false) || self.others_assign(atom));
        }
        if self.local_binding(atom).is_some_and(|b| b.captured) {
            return Ok(self.const_expr_value(right).is_none() && !self.is_inert(right)?);
        }
        Ok(may_assign(self.arena, right, atom, true))
    }

    /// Whether the local that a part of an assignment target names still has the same value when
    /// the target is written. Then its register can be used without a copy.
    pub(crate) fn stays_until_write(
        &mut self,
        part: ExprId,
        usage: TargetUse,
    ) -> Result<bool, JsError> {
        let (value, reads) = match usage {
            TargetUse::Unknown => return Ok(false),
            TargetUse::Store(value) => (value, false),
            TargetUse::Update(value) => (value, true),
        };
        if reads && named_result(self.arena, part).is_some_and(|atom| self.others_assign(atom)) {
            return Ok(false);
        }
        Ok(!self.may_change_local(part, value)?)
    }

    /// Whether evaluating `value` runs no user code and cannot throw: a global or `with` name may
    /// run a getter, and a `let` or `this` may not be initialized yet.
    pub(crate) fn is_inert(&mut self, value: ExprId) -> Result<bool, JsError> {
        let node = self.arena.expr(unwrap_paren(self.arena, value));
        Ok(match node.kind {
            ExprKind::Identifier(atom) => match self.resolve_name(atom)? {
                Resolved::Global | Resolved::Dynamic { .. } => false,
                Resolved::Local {
                    needs_tdz,
                    init_pos,
                    ..
                }
                | Resolved::WideLocal {
                    needs_tdz,
                    init_pos,
                    ..
                }
                | Resolved::Upval {
                    needs_tdz,
                    init_pos,
                    ..
                } => !needs_tdz || node.span.start >= init_pos,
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
fn may_assign(arena: &AstArena, expr: ExprId, name: Atom, shared: bool) -> bool {
    if expr.is_none() {
        return false;
    }
    let sub = |expr: ExprId| may_assign(arena, expr, name, shared);
    match &arena.expr(expr).kind {
        ExprKind::Assign { target, value, .. } => {
            assigns(arena, *target, name, shared) || sub(*value)
        }
        ExprKind::Update { arg, .. } => assigns(arena, *arg, name, shared),
        ExprKind::Call { callee, args, .. } | ExprKind::New { callee, args } if !shared => {
            sub(*callee) || arena.expr_items(*args).iter().any(|&arg| sub(arg))
        }
        ExprKind::Spread { arg } | ExprKind::Yield { arg, .. } | ExprKind::Await { arg }
            if !shared =>
        {
            sub(*arg)
        }
        ExprKind::Array { elems } if !shared => arena
            .array_elems(*elems)
            .iter()
            .any(|elem| matches!(elem, ArrayElem::Expr(elem) if sub(*elem))),
        ExprKind::Object { props } if !shared => {
            arena
                .prop_items(*props)
                .iter()
                .any(|prop| match &arena.props[prop.0 as usize] {
                    PropAst::Init { key, value, .. } => {
                        computed(key).is_some_and(sub) || sub(*value)
                    }
                    PropAst::Method { key, .. } => computed(key).is_some_and(sub),
                    PropAst::Spread { arg } => sub(*arg),
                    PropAst::CoverInitialized { .. } => true,
                })
        }
        ExprKind::Template { parts } if !shared => arena
            .template_parts(*parts)
            .iter()
            .any(|part| matches!(part, TemplatePart::Expr(part) if sub(*part))),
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

fn computed(key: &PropKey) -> Option<ExprId> {
    match key {
        PropKey::Computed(key) => Some(*key),
        _ => None,
    }
}

fn assigns(arena: &AstArena, target: ExprId, name: Atom, shared: bool) -> bool {
    let target = unwrap_paren(arena, target);
    match arena.expr(target).kind {
        ExprKind::Identifier(atom) => atom == name,
        ExprKind::Array { .. } | ExprKind::Object { .. } => true,
        _ => may_assign(arena, target, name, shared),
    }
}
