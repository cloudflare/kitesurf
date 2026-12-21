// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lvalue span collection for identifiers compiled under dynamic `with` scopes.

use crate::error::Span;
use crate::parser::ast::*;

pub(crate) const PLAIN_MARK: u32 = 1 << 31;

fn with_lvalue_ident(arena: &AstArena, expr: ExprId) -> Option<Span> {
    let mut id = expr;
    while let ExprKind::Paren { inner } = arena.expr(id).kind {
        id = inner;
    }
    let node = arena.expr(id);
    matches!(node.kind, ExprKind::Identifier(_)).then_some(node.span)
}

fn collect_pat_lvalue(arena: &AstArena, pat: PatId, out: &mut Vec<(u32, u32)>) {
    if pat.is_none() {
        return;
    }
    match &arena.pat(pat).kind {
        PatKind::Ident(_) => {}
        PatKind::Array { elems } => {
            for &elem in arena.pat_items(*elems) {
                collect_pat_lvalue(arena, elem, out);
            }
        }
        PatKind::Object { props } => {
            for prop in arena.pat_props(*props) {
                match prop {
                    PatProp::KeyValue { key, value } => {
                        if let PropKey::Computed(expr) = key {
                            collect_expr_lvalue(arena, *expr, out);
                        }
                        collect_pat_lvalue(arena, *value, out);
                    }
                    PatProp::Shorthand { init, .. } => collect_expr_lvalue(arena, *init, out),
                    PatProp::Rest(rest) => collect_pat_lvalue(arena, *rest, out),
                }
            }
        }
        PatKind::Default { pat, init } => {
            collect_pat_lvalue(arena, *pat, out);
            collect_expr_lvalue(arena, *init, out);
        }
        PatKind::Rest(inner) => collect_pat_lvalue(arena, *inner, out),
    }
}

fn collect_expr_lvalue(arena: &AstArena, expr: ExprId, out: &mut Vec<(u32, u32)>) {
    if expr.is_none() {
        return;
    }
    let node = arena.expr(expr);
    match &node.kind {
        ExprKind::Array { elems } => {
            for elem in arena.array_elems(*elems) {
                if let ArrayElem::Expr(expr) = elem {
                    collect_expr_lvalue(arena, *expr, out);
                }
            }
        }
        ExprKind::Object { props } => {
            for prop in arena.prop_items(*props) {
                match &arena.props[prop.0 as usize] {
                    PropAst::Init { key, value, .. } => {
                        if let PropKey::Computed(expr) = key {
                            collect_expr_lvalue(arena, *expr, out);
                        }
                        collect_expr_lvalue(arena, *value, out);
                    }
                    PropAst::Method { key, func, .. } => {
                        if let PropKey::Computed(expr) = key {
                            collect_expr_lvalue(arena, *expr, out);
                        }
                        collect_function_lvalue(arena, *func, out);
                    }
                    PropAst::Spread { arg } => collect_expr_lvalue(arena, *arg, out),
                    PropAst::CoverInitialized { init, .. } => {
                        collect_expr_lvalue(arena, *init, out)
                    }
                }
            }
        }
        ExprKind::Template { parts } => {
            for part in arena.template_parts(*parts) {
                if let TemplatePart::Expr(expr) = part {
                    collect_expr_lvalue(arena, *expr, out);
                }
            }
        }
        ExprKind::TaggedTemplate { tag, parts } => {
            collect_expr_lvalue(arena, *tag, out);
            for part in arena.template_parts(*parts) {
                if let TemplatePart::Expr(expr) = part {
                    collect_expr_lvalue(arena, *expr, out);
                }
            }
        }
        ExprKind::Function(func) | ExprKind::Arrow(func) => {
            collect_function_lvalue(arena, *func, out)
        }
        ExprKind::Class(class) => collect_class_lvalue(arena, *class, out),
        ExprKind::Unary { arg, .. } => collect_expr_lvalue(arena, *arg, out),
        ExprKind::Update { arg, .. } => {
            if let Some(span) = with_lvalue_ident(arena, *arg) {
                out.push((span.start, span.end));
                out.push((node.span.start, node.span.end));
            }
            collect_expr_lvalue(arena, *arg, out);
        }
        ExprKind::Binary { left, right, .. } | ExprKind::Logical { left, right, .. } => {
            collect_expr_lvalue(arena, *left, out);
            collect_expr_lvalue(arena, *right, out);
        }
        ExprKind::Assign { op, target, value } => {
            if let Some(span) = with_lvalue_ident(arena, *target) {
                if *op == AssignOp::Assign {
                    out.push((node.span.start | PLAIN_MARK, node.span.end));
                } else {
                    out.push((span.start, span.end));
                    out.push((node.span.start, node.span.end));
                }
            }
            collect_expr_lvalue(arena, *target, out);
            collect_expr_lvalue(arena, *value, out);
        }
        ExprKind::Conditional {
            test,
            consequent,
            alternate,
        } => {
            collect_expr_lvalue(arena, *test, out);
            collect_expr_lvalue(arena, *consequent, out);
            collect_expr_lvalue(arena, *alternate, out);
        }
        ExprKind::Sequence { items } => {
            for &item in arena.expr_items(*items) {
                collect_expr_lvalue(arena, item, out);
            }
        }
        ExprKind::Member {
            object, property, ..
        } => {
            collect_expr_lvalue(arena, *object, out);
            if let MemberProp::Expr(expr) = property {
                collect_expr_lvalue(arena, *expr, out);
            }
        }
        ExprKind::Call { callee, args, .. } => {
            collect_expr_lvalue(arena, *callee, out);
            for &arg in arena.expr_items(*args) {
                collect_expr_lvalue(arena, arg, out);
            }
        }
        ExprKind::New { callee, args } => {
            collect_expr_lvalue(arena, *callee, out);
            for &arg in arena.expr_items(*args) {
                collect_expr_lvalue(arena, arg, out);
            }
        }
        ExprKind::Spread { arg } | ExprKind::Yield { arg, .. } | ExprKind::Await { arg } => {
            collect_expr_lvalue(arena, *arg, out)
        }
        ExprKind::ImportCall { args } => {
            for &arg in arena.expr_items(*args) {
                collect_expr_lvalue(arena, arg, out);
            }
        }
        ExprKind::Paren { inner } => collect_expr_lvalue(arena, *inner, out),
        _ => {}
    }
}

fn collect_function_lvalue(arena: &AstArena, func: FnId, out: &mut Vec<(u32, u32)>) {
    let node = &arena.functions[func.0 as usize];
    for &pat in arena.pat_items(node.params) {
        collect_pat_lvalue(arena, pat, out);
    }
    if !node.expr_body.is_none() {
        collect_expr_lvalue(arena, node.expr_body, out);
    } else {
        for &stmt in arena.stmt_items(node.body) {
            collect_stmt_lvalue(arena, stmt, out);
        }
    }
}

fn collect_class_lvalue(arena: &AstArena, class: ClassId, out: &mut Vec<(u32, u32)>) {
    let node = &arena.classes[class.0 as usize];
    collect_expr_lvalue(arena, node.heritage, out);
    for elem in arena.class_elems(node.elems) {
        match elem {
            ClassElementAst::Method { key, func, .. } => {
                if let PropKey::Computed(expr) = key {
                    collect_expr_lvalue(arena, *expr, out);
                }
                collect_function_lvalue(arena, *func, out);
            }
            ClassElementAst::Field { key, value, .. } => {
                if let PropKey::Computed(expr) = key {
                    collect_expr_lvalue(arena, *expr, out);
                }
                collect_expr_lvalue(arena, *value, out);
            }
            ClassElementAst::StaticBlock { body, .. } => {
                for &stmt in arena.stmt_items(*body) {
                    collect_stmt_lvalue(arena, stmt, out);
                }
            }
        }
    }
}

pub(crate) fn collect_stmt_lvalue(arena: &AstArena, stmt: StmtId, out: &mut Vec<(u32, u32)>) {
    if stmt.is_none() {
        return;
    }
    match &arena.stmt(stmt).kind {
        StmtKind::Block { body } => {
            for &child in arena.stmt_items(*body) {
                collect_stmt_lvalue(arena, child, out);
            }
        }
        StmtKind::Expr { expr }
        | StmtKind::Throw { arg: expr }
        | StmtKind::Return { arg: expr } => collect_expr_lvalue(arena, *expr, out),
        StmtKind::VarDecl { decls, .. } => {
            for decl in arena.declarators(*decls) {
                collect_pat_lvalue(arena, decl.pat, out);
                collect_expr_lvalue(arena, decl.init, out);
            }
        }
        StmtKind::If {
            test,
            consequent,
            alternate,
        } => {
            collect_expr_lvalue(arena, *test, out);
            collect_stmt_lvalue(arena, *consequent, out);
            collect_stmt_lvalue(arena, *alternate, out);
        }
        StmtKind::For {
            init,
            test,
            update,
            body,
        } => {
            match init {
                ForInit::Expr(expr) => collect_expr_lvalue(arena, *expr, out),
                ForInit::Var(_, decls) => {
                    for decl in arena.declarators(*decls) {
                        collect_pat_lvalue(arena, decl.pat, out);
                        collect_expr_lvalue(arena, decl.init, out);
                    }
                }
                ForInit::None => {}
            }
            collect_expr_lvalue(arena, *test, out);
            collect_expr_lvalue(arena, *update, out);
            collect_stmt_lvalue(arena, *body, out);
        }
        StmtKind::ForIn { left, right, body }
        | StmtKind::ForOf {
            left, right, body, ..
        } => {
            match left {
                ForHead::Expr(expr) => collect_expr_lvalue(arena, *expr, out),
                ForHead::Var(_, decls) => {
                    for decl in arena.declarators(*decls) {
                        collect_pat_lvalue(arena, decl.pat, out);
                        collect_expr_lvalue(arena, decl.init, out);
                    }
                }
            }
            collect_expr_lvalue(arena, *right, out);
            collect_stmt_lvalue(arena, *body, out);
        }
        StmtKind::While { test, body } | StmtKind::DoWhile { test, body } => {
            collect_expr_lvalue(arena, *test, out);
            collect_stmt_lvalue(arena, *body, out);
        }
        StmtKind::Switch {
            discriminant,
            cases,
        } => {
            collect_expr_lvalue(arena, *discriminant, out);
            for case in arena.cases(*cases) {
                collect_expr_lvalue(arena, case.test, out);
                for &child in arena.stmt_items(case.consequent) {
                    collect_stmt_lvalue(arena, child, out);
                }
            }
        }
        StmtKind::Try {
            block,
            handler,
            finalizer,
        } => {
            collect_stmt_lvalue(arena, *block, out);
            if let Some(clause) = handler {
                collect_pat_lvalue(arena, clause.param, out);
                collect_stmt_lvalue(arena, clause.body, out);
            }
            collect_stmt_lvalue(arena, *finalizer, out);
        }
        StmtKind::With { object, body } => {
            collect_expr_lvalue(arena, *object, out);
            collect_stmt_lvalue(arena, *body, out);
        }
        StmtKind::Labeled { body, .. } => collect_stmt_lvalue(arena, *body, out),
        StmtKind::FunctionDecl { func } => collect_function_lvalue(arena, *func, out),
        StmtKind::ClassDecl { class } => collect_class_lvalue(arena, *class, out),
        _ => {}
    }
}
