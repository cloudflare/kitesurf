// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared AST walker for the `arguments` and rest-parameter use scans.

use crate::atom::Atom;
use crate::nesting::NestingGuard;
use crate::parser::PError as JsError;
use crate::parser::ast::*;

pub(super) trait AstScan: Sized {
    type Ctx: Copy;

    fn deeper(&mut self) -> Result<Option<NestingGuard>, JsError>;
    fn function_guard(&mut self) -> Result<Option<NestingGuard>, JsError>;
    fn class_enter(&mut self) -> Result<Option<NestingGuard>, JsError>;
    fn class_exit(&mut self);
    fn branch_depth_mut(&mut self) -> &mut u32;
    fn binary_write(&self, write: bool) -> bool;

    fn expr(&mut self, id: ExprId, ctx: Self::Ctx, write: bool) -> Result<(), JsError>;
    fn stmt(&mut self, id: StmtId, ctx: Self::Ctx) -> Result<(), JsError>;
    fn nested_function(&mut self, id: FnId, ctx: Self::Ctx) -> Result<(), JsError>;
    fn class(&mut self, id: ClassId, ctx: Self::Ctx) -> Result<(), JsError>;

    fn declare_ident(&mut self, atom: Atom, ctx: Self::Ctx);
    fn write_ident(&mut self, atom: Atom, ctx: Self::Ctx);
    fn operand_ident(&mut self, atom: Atom, ctx: Self::Ctx, write: bool);
    fn cover_initialized(
        &mut self,
        name: Atom,
        init: ExprId,
        ctx: Self::Ctx,
        write: bool,
    ) -> Result<(), JsError>;
    fn member(
        &mut self,
        object: ExprId,
        property: MemberProp,
        optional: bool,
        write: bool,
        ctx: Self::Ctx,
    ) -> Result<(), JsError>;
    fn call(
        &mut self,
        id: ExprId,
        callee: ExprId,
        args: Range,
        optional: bool,
        ctx: Self::Ctx,
    ) -> Result<(), JsError>;
    fn new_expr(&mut self, callee: ExprId, args: Range, ctx: Self::Ctx) -> Result<(), JsError>;
    fn delete_target(&mut self, id: ExprId, ctx: Self::Ctx) -> Result<(), JsError>;

    fn function_prologue(&mut self, func: &FunctionAst, ctx: Self::Ctx);
    fn preparsed_body(
        &mut self,
        func: &FunctionAst,
        free_refs: &[Atom],
        no_refs: bool,
        ctx: Self::Ctx,
    );

    fn class_field(&mut self, value: ExprId, ctx: Self::Ctx) -> Result<(), JsError>;
    fn class_static_block(&mut self, body: Range, ctx: Self::Ctx) -> Result<(), JsError>;

    fn if_stmt(&mut self, id: StmtId, ctx: Self::Ctx) -> Result<(), JsError>;
    fn for_of_right(
        &mut self,
        is_await: bool,
        right: ExprId,
        ctx: Self::Ctx,
    ) -> Result<(), JsError>;
    fn with_enter(&mut self, ctx: Self::Ctx) -> Self::Ctx;
    fn function_decl(&mut self, func: FnId, ctx: Self::Ctx) -> Result<(), JsError>;
    fn class_decl(&mut self, class: ClassId, ctx: Self::Ctx) -> Result<(), JsError>;
}

fn in_branch<S: AstScan, R>(
    s: &mut S,
    f: impl FnOnce(&mut S) -> Result<R, JsError>,
) -> Result<R, JsError> {
    *s.branch_depth_mut() += 1;
    let result = f(s);
    *s.branch_depth_mut() -= 1;
    result
}

fn walk_prop_key<S: AstScan>(s: &mut S, key: PropKey, ctx: S::Ctx) -> Result<(), JsError> {
    if let PropKey::Computed(expr) = key {
        s.expr(expr, ctx, false)?;
    }
    Ok(())
}

fn walk_template<S: AstScan>(
    s: &mut S,
    arena: &AstArena,
    parts: Range,
    ctx: S::Ctx,
) -> Result<(), JsError> {
    for part in arena.template_parts(parts) {
        if let TemplatePart::Expr(id) = part {
            let id = *id;
            s.expr(id, ctx, false)?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PatPass {
    Declares,
    Defaults,
    Writes,
}

fn walk_pattern<S: AstScan>(
    s: &mut S,
    arena: &AstArena,
    pat: PatId,
    ctx: S::Ctx,
    pass: PatPass,
) -> Result<(), JsError> {
    if pat.is_none() {
        return Ok(());
    }
    let Some(_guard) = s.deeper()? else {
        return Ok(());
    };
    match &arena.pat(pat).kind {
        PatKind::Ident(atom) => {
            if pass == PatPass::Declares {
                s.declare_ident(*atom, ctx);
            } else if pass == PatPass::Writes {
                s.write_ident(*atom, ctx);
            }
        }
        PatKind::Default { pat, init } => {
            let (inner, init) = (*pat, *init);
            walk_pattern(s, arena, inner, ctx, pass)?;
            if pass != PatPass::Declares {
                s.expr(init, ctx, false)?;
            }
        }
        PatKind::Rest(inner) => {
            let inner = *inner;
            walk_pattern(s, arena, inner, ctx, pass)?;
        }
        PatKind::Array { elems } => {
            let elems = *elems;
            for &elem in arena.pat_items(elems) {
                walk_pattern(s, arena, elem, ctx, pass)?;
            }
        }
        PatKind::Object { props } => {
            let props = *props;
            for prop in arena.pat_props(props) {
                match prop {
                    PatProp::KeyValue { key, value } => {
                        let (key, value) = (*key, *value);
                        if pass != PatPass::Declares {
                            walk_prop_key(s, key, ctx)?;
                        }
                        walk_pattern(s, arena, value, ctx, pass)?;
                    }
                    PatProp::Shorthand { name, init } => {
                        let (name, init) = (*name, *init);
                        if pass == PatPass::Declares {
                            s.declare_ident(name, ctx);
                        } else {
                            if pass == PatPass::Writes {
                                s.write_ident(name, ctx);
                            }
                            if !init.is_none() {
                                s.expr(init, ctx, false)?;
                            }
                        }
                    }
                    PatProp::Rest(inner) => {
                        let inner = *inner;
                        walk_pattern(s, arena, inner, ctx, pass)?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn walk_var_decl<S: AstScan>(
    s: &mut S,
    arena: &AstArena,
    kind: VarKind,
    decls: Range,
    ctx: S::Ctx,
) -> Result<(), JsError> {
    for decl in arena.declarators(decls) {
        let (pat, init) = (decl.pat, decl.init);
        walk_pattern(s, arena, pat, ctx, PatPass::Declares)?;
        walk_pattern(s, arena, pat, ctx, PatPass::Defaults)?;
        if !init.is_none() {
            s.expr(init, ctx, false)?;
            if kind == VarKind::Var {
                walk_pattern(s, arena, pat, ctx, PatPass::Writes)?;
            }
        }
    }
    Ok(())
}

fn walk_for_head<S: AstScan>(
    s: &mut S,
    arena: &AstArena,
    head: &ForHead,
    ctx: S::Ctx,
) -> Result<(), JsError> {
    match head {
        ForHead::Expr(expr) => {
            let expr = *expr;
            s.expr(expr, ctx, true)
        }
        ForHead::Var(kind, decls) => {
            let (kind, decls) = (*kind, *decls);
            for decl in arena.declarators(decls) {
                let pat = decl.pat;
                walk_pattern(s, arena, pat, ctx, PatPass::Declares)?;
                walk_pattern(s, arena, pat, ctx, PatPass::Defaults)?;
                if kind == VarKind::Var {
                    walk_pattern(s, arena, pat, ctx, PatPass::Writes)?;
                }
            }
            Ok(())
        }
    }
}

pub(super) fn walk_function<S: AstScan>(
    s: &mut S,
    arena: &AstArena,
    func: &FunctionAst,
    ctx: S::Ctx,
) -> Result<(), JsError> {
    let _guard = s.function_guard()?;
    s.function_prologue(func, ctx);
    for &pat in arena.pat_items(func.params) {
        walk_pattern(s, arena, pat, ctx, PatPass::Defaults)?;
    }
    match func.body(arena) {
        FunctionBody::Stmts { stmts, .. } => {
            for &stmt in stmts {
                s.stmt(stmt, ctx)?;
            }
            Ok(())
        }
        FunctionBody::Expr(expr_body) => s.expr(expr_body, ctx, false),
        FunctionBody::Preparsed { free_refs, no_refs } => {
            s.preparsed_body(func, free_refs, no_refs, ctx);
            Ok(())
        }
    }
}

pub(super) fn walk_class<S: AstScan>(
    s: &mut S,
    arena: &AstArena,
    id: ClassId,
    ctx: S::Ctx,
) -> Result<(), JsError> {
    let _guard = s.class_enter()?;
    let Some(class) = arena.classes.get(id.0 as usize) else {
        return Ok(());
    };
    let (heritage, elems) = (class.heritage, class.elems);
    if !heritage.is_none() {
        s.expr(heritage, ctx, false)?;
    }
    for elem in arena.class_elems(elems) {
        match elem {
            ClassElementAst::Method { key, func, .. } => {
                let (key, func) = (*key, *func);
                walk_prop_key(s, key, ctx)?;
                s.nested_function(func, ctx)?;
            }
            ClassElementAst::Field { key, value, .. } => {
                let (key, value) = (*key, *value);
                walk_prop_key(s, key, ctx)?;
                s.class_field(value, ctx)?;
            }
            ClassElementAst::StaticBlock { body, .. } => {
                let body = *body;
                s.class_static_block(body, ctx)?;
            }
        }
    }
    s.class_exit();
    Ok(())
}

pub(super) fn walk_expr<S: AstScan>(
    s: &mut S,
    arena: &AstArena,
    mut id: ExprId,
    ctx: S::Ctx,
    mut write: bool,
) -> Result<(), JsError> {
    if id.is_none() {
        return Ok(());
    }
    let Some(_guard) = s.deeper()? else {
        return Ok(());
    };
    let depth = *s.branch_depth_mut();
    // Binary, logical and conditional spines are walked iteratively because the parser accepts
    // chains deeper than the stack.
    loop {
        if id.is_none() {
            break;
        }
        let next = match &arena.expr(id).kind {
            ExprKind::Binary { left, right, .. } => {
                let (left, right) = (*left, *right);
                s.expr(right, ctx, false)?;
                write = s.binary_write(write);
                left
            }
            ExprKind::Logical { left, right, .. } => {
                let (left, right) = (*left, *right);
                in_branch(s, |scan| scan.expr(right, ctx, false))?;
                write = s.binary_write(write);
                left
            }
            ExprKind::Conditional {
                test,
                consequent,
                alternate,
            } => {
                let (test, consequent, alternate) = (*test, *consequent, *alternate);
                s.expr(test, ctx, false)?;
                *s.branch_depth_mut() += 1;
                s.expr(consequent, ctx, false)?;
                write = false;
                alternate
            }
            _ => break,
        };
        id = next;
    }
    let result = if id.is_none() {
        Ok(())
    } else {
        walk_operand(s, arena, id, ctx, write)
    };
    *s.branch_depth_mut() = depth;
    result
}

fn walk_operand<S: AstScan>(
    s: &mut S,
    arena: &AstArena,
    id: ExprId,
    ctx: S::Ctx,
    write: bool,
) -> Result<(), JsError> {
    match &arena.expr(id).kind {
        ExprKind::Binary { .. }
        | ExprKind::Logical { .. }
        | ExprKind::Conditional { .. }
        | ExprKind::Number(_)
        | ExprKind::BigInt(_)
        | ExprKind::String(_)
        | ExprKind::RegExp { .. }
        | ExprKind::Boolean(_)
        | ExprKind::Null
        | ExprKind::This
        | ExprKind::Super
        | ExprKind::MetaProperty { .. }
        | ExprKind::PrivateName(_)
        | ExprKind::ConstArray(_) => Ok(()),
        ExprKind::Identifier(atom) => {
            s.operand_ident(*atom, ctx, write);
            Ok(())
        }
        ExprKind::Paren { inner } => {
            let inner = *inner;
            s.expr(inner, ctx, write)
        }
        ExprKind::Assign { target, value, .. } => {
            let (target, value) = (*target, *value);
            s.expr(target, ctx, true)?;
            s.expr(value, ctx, false)
        }
        ExprKind::Update { arg, .. } => {
            let arg = *arg;
            s.expr(arg, ctx, true)
        }
        ExprKind::Unary { op, arg } => {
            let (op, arg) = (*op, *arg);
            if op == UnaryOp::Delete {
                s.delete_target(arg, ctx)
            } else {
                s.expr(arg, ctx, false)
            }
        }
        ExprKind::Sequence { items } => {
            let items = *items;
            for &item in arena.expr_items(items) {
                s.expr(item, ctx, false)?;
            }
            Ok(())
        }
        ExprKind::Array { elems } => {
            let elems = *elems;
            for elem in arena.array_elems(elems) {
                if let ArrayElem::Expr(id) = elem {
                    let id = *id;
                    s.expr(id, ctx, write)?;
                }
            }
            Ok(())
        }
        ExprKind::Object { props } => {
            let props = *props;
            for &prop_id in arena.prop_items(props) {
                let prop = &arena.props[prop_id.0 as usize];
                match prop {
                    PropAst::Init { key, value, .. } => {
                        let (key, value) = (*key, *value);
                        walk_prop_key(s, key, ctx)?;
                        s.expr(value, ctx, write)?;
                    }
                    PropAst::Method { key, func, .. } => {
                        let (key, func) = (*key, *func);
                        walk_prop_key(s, key, ctx)?;
                        s.nested_function(func, ctx)?;
                    }
                    PropAst::Spread { arg } => {
                        let arg = *arg;
                        s.expr(arg, ctx, write)?;
                    }
                    PropAst::CoverInitialized { name, init } => {
                        let (name, init) = (*name, *init);
                        s.cover_initialized(name, init, ctx, write)?;
                    }
                }
            }
            Ok(())
        }
        ExprKind::Spread { arg } => {
            let arg = *arg;
            s.expr(arg, ctx, write)
        }
        ExprKind::Member {
            object,
            property,
            optional,
        } => {
            let (object, property, optional) = (*object, *property, *optional);
            s.member(object, property, optional, write, ctx)
        }
        ExprKind::Call {
            callee,
            args,
            optional,
        } => {
            let (callee, args, optional) = (*callee, *args, *optional);
            s.call(id, callee, args, optional, ctx)
        }
        ExprKind::New { callee, args } => {
            let (callee, args) = (*callee, *args);
            s.new_expr(callee, args, ctx)
        }
        ExprKind::Template { parts } => {
            let parts = *parts;
            walk_template(s, arena, parts, ctx)
        }
        ExprKind::TaggedTemplate { tag, parts } => {
            let (tag, parts) = (*tag, *parts);
            s.expr(tag, ctx, false)?;
            walk_template(s, arena, parts, ctx)
        }
        ExprKind::Yield { arg, .. } => {
            let arg = *arg;
            if arg.is_none() {
                Ok(())
            } else {
                s.expr(arg, ctx, false)
            }
        }
        ExprKind::Await { arg } => {
            let arg = *arg;
            s.expr(arg, ctx, false)
        }
        ExprKind::ImportCall { args } => {
            let args = *args;
            for &arg in arena.expr_items(args) {
                s.expr(arg, ctx, false)?;
            }
            Ok(())
        }
        ExprKind::Function(func) | ExprKind::Arrow(func) => {
            let func = *func;
            s.nested_function(func, ctx)
        }
        ExprKind::Class(class) => {
            let class = *class;
            s.class(class, ctx)
        }
    }
}

pub(super) fn walk_stmt<S: AstScan>(
    s: &mut S,
    arena: &AstArena,
    id: StmtId,
    ctx: S::Ctx,
) -> Result<(), JsError> {
    if id.is_none() {
        return Ok(());
    }
    let Some(_guard) = s.deeper()? else {
        return Ok(());
    };
    match &arena.stmt(id).kind {
        StmtKind::Block { body } => {
            let body = *body;
            for &stmt in arena.stmt_items(body) {
                s.stmt(stmt, ctx)?;
            }
            Ok(())
        }
        StmtKind::Empty
        | StmtKind::Break { .. }
        | StmtKind::Continue { .. }
        | StmtKind::Debugger => Ok(()),
        StmtKind::Expr { expr } => {
            let expr = *expr;
            s.expr(expr, ctx, false)
        }
        StmtKind::VarDecl { kind, decls } => {
            let (kind, decls) = (*kind, *decls);
            walk_var_decl(s, arena, kind, decls, ctx)
        }
        StmtKind::If { .. } => s.if_stmt(id, ctx),
        StmtKind::For {
            init,
            test,
            update,
            body,
        } => {
            let (test, update, body) = (*test, *update, *body);
            match init {
                ForInit::None => {}
                ForInit::Expr(expr) => {
                    let expr = *expr;
                    s.expr(expr, ctx, false)?;
                }
                ForInit::Var(kind, decls) => {
                    let (kind, decls) = (*kind, *decls);
                    walk_var_decl(s, arena, kind, decls, ctx)?;
                }
            }
            in_branch(s, |scan| {
                if !test.is_none() {
                    scan.expr(test, ctx, false)?;
                }
                if !update.is_none() {
                    scan.expr(update, ctx, false)?;
                }
                scan.stmt(body, ctx)
            })
        }
        StmtKind::ForIn { left, right, body } => {
            let (right, body) = (*right, *body);
            s.expr(right, ctx, false)?;
            walk_for_head(s, arena, left, ctx)?;
            in_branch(s, |scan| scan.stmt(body, ctx))
        }
        StmtKind::ForOf {
            is_await,
            left,
            right,
            body,
        } => {
            let (is_await, right, body) = (*is_await, *right, *body);
            s.for_of_right(is_await, right, ctx)?;
            walk_for_head(s, arena, left, ctx)?;
            in_branch(s, |scan| scan.stmt(body, ctx))
        }
        StmtKind::While { test, body } => {
            let (test, body) = (*test, *body);
            s.expr(test, ctx, false)?;
            in_branch(s, |scan| scan.stmt(body, ctx))
        }
        StmtKind::DoWhile { body, test } => {
            let (body, test) = (*body, *test);
            s.stmt(body, ctx)?;
            s.expr(test, ctx, false)
        }
        StmtKind::Switch {
            discriminant,
            cases,
        } => {
            let (discriminant, cases) = (*discriminant, *cases);
            s.expr(discriminant, ctx, false)?;
            for case in arena.cases(cases) {
                let (test, consequent) = (case.test, case.consequent);
                in_branch(s, |scan| {
                    if !test.is_none() {
                        scan.expr(test, ctx, false)?;
                    }
                    for &stmt in arena.stmt_items(consequent) {
                        scan.stmt(stmt, ctx)?;
                    }
                    Ok(())
                })?;
            }
            Ok(())
        }
        StmtKind::Try {
            block,
            handler,
            finalizer,
        } => {
            let (block, finalizer) = (*block, *finalizer);
            s.stmt(block, ctx)?;
            if let Some(clause) = handler {
                let (param, body) = (clause.param, clause.body);
                walk_pattern(s, arena, param, ctx, PatPass::Declares)?;
                walk_pattern(s, arena, param, ctx, PatPass::Defaults)?;
                in_branch(s, |scan| scan.stmt(body, ctx))?;
            }
            if !finalizer.is_none() {
                s.stmt(finalizer, ctx)?;
            }
            Ok(())
        }
        StmtKind::Throw { arg } | StmtKind::Return { arg } => {
            let arg = *arg;
            if !arg.is_none() {
                s.expr(arg, ctx, false)?;
            }
            Ok(())
        }
        StmtKind::With { object, body } => {
            let (object, body) = (*object, *body);
            let body_ctx = s.with_enter(ctx);
            s.expr(object, ctx, false)?;
            s.stmt(body, body_ctx)
        }
        StmtKind::Labeled { body, .. } => {
            let body = *body;
            s.stmt(body, ctx)
        }
        StmtKind::FunctionDecl { func } => {
            let func = *func;
            s.function_decl(func, ctx)
        }
        StmtKind::ClassDecl { class } => {
            let class = *class;
            s.class_decl(class, ctx)
        }
    }
}
