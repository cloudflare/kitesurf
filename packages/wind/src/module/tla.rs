// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Static detection of module top-level await for graph evaluation scheduling.

use crate::error::JsError;
use crate::parser::ast::{
    ArrayElem as Ae, AstArena, ClassElementAst as Ce, ClassId, ExportDecl as Ed, ExprId,
    ExprKind as Ek, ForHead as Fh, ForInit as Fi, MemberProp as Mp, ModuleItem as Mi, PatId,
    PatKind as Pt, PatProp as Pp, Program, PropAst as Pa, PropKey as Pk, Range, StmtId,
    StmtKind as Sk, TemplatePart as Tp,
};

pub(crate) fn contains_module_top_level_await(program: &Program) -> Result<bool, JsError> {
    let _nesting = crate::nesting::start();
    let a = &program.arena;
    for &id in program.module_items() {
        let found = match &a.module_items[id.0 as usize] {
            Mi::Stmt(stmt) => s(a, *stmt)?,
            Mi::Export(Ed::Declaration(stmt)) => s(a, *stmt)?,
            Mi::Export(Ed::DefaultExpr(expr)) => e(a, *expr)?,
            Mi::Export(Ed::DefaultClass(class)) => c(a, *class)?,
            _ => false,
        };
        if found {
            return Ok(true);
        }
    }
    Ok(false)
}
fn ss(a: &AstArena, range: Range) -> Result<bool, JsError> {
    for &id in a.stmt_items(range) {
        if s(a, id)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn es(a: &AstArena, range: Range) -> Result<bool, JsError> {
    for &id in a.expr_items(range) {
        if e(a, id)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn s(a: &AstArena, id: StmtId) -> Result<bool, JsError> {
    if id.is_none() {
        return Ok(false);
    }
    let _guard = crate::nesting::guard()?;
    match &a.stmt(id).kind {
        Sk::Block { body } => ss(a, *body),
        Sk::Expr { expr } | Sk::Throw { arg: expr } | Sk::Return { arg: expr } => e(a, *expr),
        Sk::VarDecl { kind, decls } => {
            if kind.is_await_using() {
                Ok(true)
            } else {
                d(a, *decls)
            }
        }
        Sk::If {
            test,
            consequent,
            alternate,
        } => {
            let mut test = *test;
            let mut consequent = *consequent;
            let mut alternate = *alternate;
            loop {
                if e(a, test)? || s(a, consequent)? {
                    return Ok(true);
                }
                if alternate.is_none() {
                    return Ok(false);
                }
                let (next_test, next_consequent, next_alternate) = match &a.stmt(alternate).kind {
                    Sk::If {
                        test,
                        consequent,
                        alternate,
                    } => (*test, *consequent, *alternate),
                    _ => return s(a, alternate),
                };
                test = next_test;
                consequent = next_consequent;
                alternate = next_alternate;
            }
        }
        Sk::For {
            init,
            test,
            update,
            body,
        } => {
            if fi(a, init)? || e(a, *test)? || e(a, *update)? || s(a, *body)? {
                Ok(true)
            } else {
                Ok(false)
            }
        }
        Sk::ForIn { left, right, body } => {
            if fh(a, left)? || e(a, *right)? || s(a, *body)? {
                Ok(true)
            } else {
                Ok(false)
            }
        }
        Sk::ForOf {
            left,
            right,
            body,
            is_await,
        } => {
            if *is_await || fh(a, left)? || e(a, *right)? || s(a, *body)? {
                Ok(true)
            } else {
                Ok(false)
            }
        }
        Sk::While { test, body } => {
            if e(a, *test)? || s(a, *body)? {
                Ok(true)
            } else {
                Ok(false)
            }
        }
        Sk::DoWhile { body, test } => {
            if s(a, *body)? || e(a, *test)? {
                Ok(true)
            } else {
                Ok(false)
            }
        }
        Sk::Switch {
            discriminant,
            cases,
        } => {
            if e(a, *discriminant)? {
                return Ok(true);
            }
            for case in a.cases(*cases) {
                if e(a, case.test)? || ss(a, case.consequent)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        Sk::Try {
            block,
            handler,
            finalizer,
        } => {
            if s(a, *block)? {
                return Ok(true);
            }
            if let Some(catch) = handler
                && (b(a, catch.param)? || s(a, catch.body)?)
            {
                return Ok(true);
            }
            s(a, *finalizer)
        }
        Sk::Labeled { body, .. } => s(a, *body),
        Sk::ClassDecl { class } => c(a, *class),
        _ => Ok(false),
    }
}
fn d(a: &AstArena, range: Range) -> Result<bool, JsError> {
    for decl in a.declarators(range) {
        if b(a, decl.pat)? || e(a, decl.init)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn b(a: &AstArena, id: PatId) -> Result<bool, JsError> {
    if id.is_none() {
        return Ok(false);
    }
    let _guard = crate::nesting::guard()?;
    match &a.pat(id).kind {
        Pt::Ident(_) => Ok(false),
        Pt::Array { elems } => {
            for &x in a.pat_items(*elems) {
                if b(a, x)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        Pt::Object { props } => {
            for x in a.pat_props(*props) {
                if bp(a, x)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        Pt::Default { pat, init } => {
            if b(a, *pat)? || e(a, *init)? {
                Ok(true)
            } else {
                Ok(false)
            }
        }
        Pt::Rest(pat) => b(a, *pat),
    }
}
fn bp(a: &AstArena, prop: &Pp) -> Result<bool, JsError> {
    match prop {
        Pp::KeyValue { key, value } => {
            if k(a, key)? || b(a, *value)? {
                Ok(true)
            } else {
                Ok(false)
            }
        }
        Pp::Shorthand { init, .. } => e(a, *init),
        Pp::Rest(pat) => b(a, *pat),
    }
}
fn fi(a: &AstArena, init: &Fi) -> Result<bool, JsError> {
    match init {
        Fi::None => Ok(false),
        Fi::Expr(expr) => e(a, *expr),
        Fi::Var(kind, decls) => {
            if kind.is_await_using() {
                Ok(true)
            } else {
                d(a, *decls)
            }
        }
    }
}
fn fh(a: &AstArena, head: &Fh) -> Result<bool, JsError> {
    match head {
        Fh::Var(kind, decls) => {
            if kind.is_await_using() {
                Ok(true)
            } else {
                d(a, *decls)
            }
        }
        Fh::Expr(expr) => e(a, *expr),
    }
}
fn e(a: &AstArena, id: ExprId) -> Result<bool, JsError> {
    if id.is_none() {
        return Ok(false);
    }
    let _guard = crate::nesting::guard()?;
    let mut id = id;
    loop {
        if id.is_none() {
            return Ok(false);
        }
        let (test, consequent, alternate) = match &a.expr(id).kind {
            Ek::Conditional {
                test,
                consequent,
                alternate,
            } => (*test, *consequent, *alternate),
            _ => break,
        };
        if e(a, test)? || e(a, consequent)? {
            return Ok(true);
        }
        id = alternate;
    }
    match &a.expr(id).kind {
        Ek::Await { .. } => Ok(true),
        Ek::Array { elems } => {
            for x in a.array_elems(*elems) {
                if let Ae::Expr(id) = x
                    && e(a, *id)?
                {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        Ek::Object { props } => {
            for &id in a.prop_items(*props) {
                if p(a, &a.props[id.0 as usize])? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        Ek::Template { parts } => t(a, *parts),
        Ek::TaggedTemplate { tag, parts } => {
            if e(a, *tag)? || t(a, *parts)? {
                Ok(true)
            } else {
                Ok(false)
            }
        }
        Ek::Class(class) => c(a, *class),
        Ek::Unary { arg, .. }
        | Ek::Update { arg, .. }
        | Ek::Spread { arg }
        | Ek::Yield { arg, .. }
        | Ek::Paren { inner: arg } => e(a, *arg),
        Ek::Binary { left, right, .. } | Ek::Logical { left, right, .. } => {
            if e(a, *left)? || e(a, *right)? {
                Ok(true)
            } else {
                Ok(false)
            }
        }
        Ek::Assign { target, value, .. } => {
            if e(a, *target)? || e(a, *value)? {
                Ok(true)
            } else {
                Ok(false)
            }
        }
        Ek::Sequence { items } => es(a, *items),
        Ek::Member {
            object, property, ..
        } => {
            if e(a, *object)? {
                return Ok(true);
            }
            match property {
                Mp::Expr(x) => e(a, *x),
                _ => Ok(false),
            }
        }
        Ek::Call { callee, args, .. } | Ek::New { callee, args } => {
            if e(a, *callee)? {
                return Ok(true);
            }
            es(a, *args)
        }
        Ek::ImportCall { args } => es(a, *args),
        _ => Ok(false),
    }
}
fn p(a: &AstArena, prop: &Pa) -> Result<bool, JsError> {
    match prop {
        Pa::Init { key, value, .. } => {
            if k(a, key)? || e(a, *value)? {
                Ok(true)
            } else {
                Ok(false)
            }
        }
        Pa::Method { key, .. } => k(a, key),
        Pa::Spread { arg } | Pa::CoverInitialized { init: arg, .. } => e(a, *arg),
    }
}
fn k(a: &AstArena, key: &Pk) -> Result<bool, JsError> {
    match key {
        Pk::Computed(x) => e(a, *x),
        _ => Ok(false),
    }
}
fn t(a: &AstArena, range: Range) -> Result<bool, JsError> {
    for x in a.template_parts(range) {
        if let Tp::Expr(x) = x
            && e(a, *x)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}
fn c(a: &AstArena, id: ClassId) -> Result<bool, JsError> {
    let _guard = crate::nesting::guard()?;
    let class = &a.classes[id.0 as usize];
    if e(a, class.heritage)? {
        return Ok(true);
    }
    for x in a.class_elems(class.elems) {
        if ce(a, x)? {
            return Ok(true);
        }
    }
    Ok(false)
}
// Only heritage and computed keys evaluate in the module body: methods, field initializers
// and static blocks are function bodies of their own, so an await there is not top-level.
fn ce(a: &AstArena, elem: &Ce) -> Result<bool, JsError> {
    match elem {
        Ce::Method { key, .. } | Ce::Field { key, .. } => k(a, key),
        Ce::StaticBlock { .. } => Ok(false),
    }
}
