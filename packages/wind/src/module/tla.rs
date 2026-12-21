// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Static detection of module top-level await for graph evaluation scheduling.

use crate::parser::ast::{
    ArrayElem as Ae, AstArena, ClassElementAst as Ce, ClassId, ExportDecl as Ed, ExprId,
    ExprKind as Ek, ForHead as Fh, ForInit as Fi, MemberProp as Mp, ModuleItem as Mi, PatId,
    PatKind as Pt, PatProp as Pp, Program, PropAst as Pa, PropKey as Pk, Range, StmtId,
    StmtKind as Sk, TemplatePart as Tp,
};

pub(crate) fn contains_module_top_level_await(program: &Program) -> bool {
    let a = &program.arena;
    program
        .module_items()
        .iter()
        .any(|&id| match &a.module_items[id.0 as usize] {
            Mi::Stmt(stmt) => s(a, *stmt),
            Mi::Export(Ed::Declaration(stmt)) => s(a, *stmt),
            Mi::Export(Ed::DefaultExpr(expr)) => e(a, *expr),
            Mi::Export(Ed::DefaultClass(class)) => c(a, *class),
            _ => false,
        })
}
fn ss(a: &AstArena, range: Range) -> bool {
    a.stmt_items(range).iter().any(|&id| s(a, id))
}
fn es(a: &AstArena, range: Range) -> bool {
    a.expr_items(range).iter().any(|&id| e(a, id))
}
fn s(a: &AstArena, id: StmtId) -> bool {
    if id.is_none() {
        return false;
    }
    match &a.stmt(id).kind {
        Sk::Block { body } => ss(a, *body),
        Sk::Expr { expr } | Sk::Throw { arg: expr } | Sk::Return { arg: expr } => e(a, *expr),
        Sk::VarDecl { kind, decls } => kind.is_await_using() || d(a, *decls),
        Sk::If {
            test,
            consequent,
            alternate,
        } => e(a, *test) || s(a, *consequent) || s(a, *alternate),
        Sk::For {
            init,
            test,
            update,
            body,
        } => fi(a, init) || e(a, *test) || e(a, *update) || s(a, *body),
        Sk::ForIn { left, right, body } => fh(a, left) || e(a, *right) || s(a, *body),
        Sk::ForOf {
            left,
            right,
            body,
            is_await,
        } => *is_await || fh(a, left) || e(a, *right) || s(a, *body),
        Sk::While { test, body } => e(a, *test) || s(a, *body),
        Sk::DoWhile { body, test } => s(a, *body) || e(a, *test),
        Sk::Switch {
            discriminant,
            cases,
        } => {
            e(a, *discriminant)
                || a.cases(*cases)
                    .iter()
                    .any(|case| e(a, case.test) || ss(a, case.consequent))
        }
        Sk::Try {
            block,
            handler,
            finalizer,
        } => {
            s(a, *block)
                || matches!(handler, Some(catch) if b(a, catch.param) || s(a, catch.body))
                || s(a, *finalizer)
        }
        Sk::Labeled { body, .. } => s(a, *body),
        Sk::ClassDecl { class } => c(a, *class),
        _ => false,
    }
}
fn d(a: &AstArena, range: Range) -> bool {
    a.declarators(range)
        .iter()
        .any(|decl| b(a, decl.pat) || e(a, decl.init))
}
fn b(a: &AstArena, id: PatId) -> bool {
    if id.is_none() {
        return false;
    }
    match &a.pat(id).kind {
        Pt::Ident(_) => false,
        Pt::Array { elems } => a.pat_items(*elems).iter().any(|&x| b(a, x)),
        Pt::Object { props } => a.pat_props(*props).iter().any(|x| bp(a, x)),
        Pt::Default { pat, init } => b(a, *pat) || e(a, *init),
        Pt::Rest(pat) => b(a, *pat),
    }
}
fn bp(a: &AstArena, prop: &Pp) -> bool {
    match prop {
        Pp::KeyValue { key, value } => k(a, key) || b(a, *value),
        Pp::Shorthand { init, .. } => e(a, *init),
        Pp::Rest(pat) => b(a, *pat),
    }
}
fn fi(a: &AstArena, init: &Fi) -> bool {
    match init {
        Fi::None => false,
        Fi::Expr(expr) => e(a, *expr),
        Fi::Var(kind, decls) => kind.is_await_using() || d(a, *decls),
    }
}
fn fh(a: &AstArena, head: &Fh) -> bool {
    match head {
        Fh::Var(kind, decls) => kind.is_await_using() || d(a, *decls),
        Fh::Expr(expr) => e(a, *expr),
    }
}
fn e(a: &AstArena, id: ExprId) -> bool {
    if id.is_none() {
        return false;
    }
    match &a.expr(id).kind {
        Ek::Await { .. } => true,
        Ek::Array { elems } => a
            .array_elems(*elems)
            .iter()
            .any(|x| matches!(x, Ae::Expr(id) if e(a, *id))),
        Ek::Object { props } => a
            .prop_items(*props)
            .iter()
            .any(|&id| p(a, &a.props[id.0 as usize])),
        Ek::Template { parts } => t(a, *parts),
        Ek::TaggedTemplate { tag, parts } => e(a, *tag) || t(a, *parts),
        Ek::Class(class) => c(a, *class),
        Ek::Unary { arg, .. }
        | Ek::Update { arg, .. }
        | Ek::Spread { arg }
        | Ek::Yield { arg, .. }
        | Ek::Paren { inner: arg } => e(a, *arg),
        Ek::Binary { left, right, .. } | Ek::Logical { left, right, .. } => {
            e(a, *left) || e(a, *right)
        }
        Ek::Assign { target, value, .. } => e(a, *target) || e(a, *value),
        Ek::Conditional {
            test,
            consequent,
            alternate,
        } => e(a, *test) || e(a, *consequent) || e(a, *alternate),
        Ek::Sequence { items } => es(a, *items),
        Ek::Member {
            object, property, ..
        } => e(a, *object) || matches!(property, Mp::Expr(x) if e(a, *x)),
        Ek::Call { callee, args, .. } | Ek::New { callee, args } => e(a, *callee) || es(a, *args),
        Ek::ImportCall { args } => es(a, *args),
        _ => false,
    }
}
fn p(a: &AstArena, prop: &Pa) -> bool {
    match prop {
        Pa::Init { key, value, .. } => k(a, key) || e(a, *value),
        Pa::Method { key, .. } => k(a, key),
        Pa::Spread { arg } | Pa::CoverInitialized { init: arg, .. } => e(a, *arg),
    }
}
fn k(a: &AstArena, key: &Pk) -> bool {
    matches!(key, Pk::Computed(x) if e(a, *x))
}
fn t(a: &AstArena, range: Range) -> bool {
    a.template_parts(range)
        .iter()
        .any(|x| matches!(x, Tp::Expr(x) if e(a, *x)))
}
fn c(a: &AstArena, id: ClassId) -> bool {
    let class = &a.classes[id.0 as usize];
    e(a, class.heritage) || a.class_elems(class.elems).iter().any(|x| ce(a, x))
}
// Only heritage and computed keys evaluate in the module body: methods, field initializers
// and static blocks are function bodies of their own, so an await there is not top-level.
fn ce(a: &AstArena, elem: &Ce) -> bool {
    match elem {
        Ce::Method { key, .. } | Ce::Field { key, .. } => k(a, key),
        Ce::StaticBlock { .. } => false,
    }
}
