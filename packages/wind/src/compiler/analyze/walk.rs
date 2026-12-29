// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Single traversal over statements and expressions for scope and local analysis, plus the
//! shared callback walker used by the argument and rest-parameter scans.

use alloc::vec::Vec;

use crate::collections::FxHashMap;
use smallvec::{SmallVec, smallvec};

use crate::atom::Atom;
use crate::compiler::expr::{compound_binary, unwrap_paren};
use crate::compiler::scope::{BindingKind, NameList, pattern_names};
use crate::nesting::NestingGuard;
use crate::parser::PError as JsError;
use crate::parser::ast::visit::AstVisitor;
use crate::parser::ast::*;

use super::value_facts::{Fact, Kind};

// ---- shared callback walker ----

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
                        walk_shorthand_prop(s, *name, *init, ctx, pass)?;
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

fn walk_shorthand_prop<S: AstScan>(
    s: &mut S,
    name: Atom,
    init: ExprId,
    ctx: S::Ctx,
    pass: PatPass,
) -> Result<(), JsError> {
    if pass == PatPass::Declares {
        s.declare_ident(name, ctx);
        return Ok(());
    }
    if pass == PatPass::Writes {
        s.write_ident(name, ctx);
    }
    if !init.is_none() {
        s.expr(init, ctx, false)?;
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
                let (pat, init) = (decl.pat, decl.init);
                walk_pattern(s, arena, pat, ctx, PatPass::Declares)?;
                walk_pattern(s, arena, pat, ctx, PatPass::Defaults)?;
                if !init.is_none() {
                    s.expr(init, ctx, false)?;
                }
                if kind == VarKind::Var {
                    walk_pattern(s, arena, pat, ctx, PatPass::Writes)?;
                }
            }
            Ok(())
        }
    }
}

pub(super) fn scan_function<S: AstScan>(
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

pub(super) fn scan_class<S: AstScan>(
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

#[optimize(size)]
pub(super) fn scan_expr<S: AstScan>(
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
    let mut pending: SmallVec<[(ExprId, bool, u32); 8]> = SmallVec::new();
    let result = loop {
        if id.is_none() {
            match pending.pop() {
                Some((next, next_write, next_depth)) => {
                    id = next;
                    write = next_write;
                    *s.branch_depth_mut() = next_depth;
                    continue;
                }
                None => break Ok(()),
            }
        }
        let next = match &arena.expr(id).kind {
            ExprKind::Binary { left, right, .. } => {
                let (left, right) = (*left, *right);
                if !left.is_none() {
                    let next_write = s.binary_write(write);
                    let next_depth = *s.branch_depth_mut();
                    pending.push((left, next_write, next_depth));
                }
                write = false;
                right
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
            ExprKind::Unary { op, arg } if *op != UnaryOp::Delete => {
                write = false;
                *arg
            }
            _ => {
                let result = walk_operand(s, arena, id, ctx, write);
                if let Err(error) = result {
                    break Err(error);
                }
                match pending.pop() {
                    Some((next, next_write, next_depth)) => {
                        id = next;
                        write = next_write;
                        *s.branch_depth_mut() = next_depth;
                        continue;
                    }
                    None => break Ok(()),
                }
            }
        };
        id = next;
    };
    *s.branch_depth_mut() = depth;
    result
}

#[inline(never)]
#[optimize(size)]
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

pub(super) fn scan_stmt<S: AstScan>(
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

// ---- facts and scope visitor ----

/// Receives what a walk over statements and expressions finds. Nested functions and classes are
/// walked like the code around them.
pub(crate) trait Visit {
    fn needs_expr(&self) -> bool {
        false
    }

    fn identifier(&mut self, _: Atom, _start: u32) {}
    fn eval_call(&mut self, _start: u32) {}
    fn expr(&mut self, _: &AstArena, _: ExprId) {}
    fn declarator(&mut self, _: &AstArena, _: VarKind, _: &VarDeclarator) {}
    fn loop_head(&mut self, _: &AstArena, _: &ForHead) {}
    fn catch_param(&mut self, _: &AstArena, _: PatId) {}
    fn with_statement(&mut self) {}
    fn closure(&mut self) {}
    fn enter_loop(&mut self) {}
    fn leave_loop(&mut self) {}
}

/// Expressions that are still to be visited. This runs for each expression below every block
/// with a `let`, so it must not allocate for short ones.
type Pending = SmallVec<[ExprId; 8]>;

pub(crate) const SMALL_TRACKER: usize = 16;

fn push_expr_children(arena: &AstArena, id: ExprId, pending: &mut Pending) {
    match &arena.expr(id).kind {
        ExprKind::Array { elems } => {
            for elem in arena.array_elems(*elems).iter().rev() {
                if let ArrayElem::Expr(e) = elem {
                    pending.push(*e);
                }
            }
        }
        ExprKind::Template { parts } => push_template_children(arena, *parts, pending),
        ExprKind::TaggedTemplate { tag, parts } => {
            push_template_children(arena, *parts, pending);
            pending.push(*tag);
        }
        ExprKind::Conditional {
            test,
            consequent,
            alternate,
        } => {
            pending.push(*alternate);
            pending.push(*consequent);
            pending.push(*test);
        }
        ExprKind::Sequence { items } | ExprKind::ImportCall { args: items } => {
            for &item in arena.expr_items(*items).iter().rev() {
                pending.push(item);
            }
        }
        ExprKind::New { callee, args } => {
            for &arg in arena.expr_items(*args).iter().rev() {
                pending.push(arg);
            }
            pending.push(*callee);
        }
        ExprKind::Yield { arg, .. } => pending.push(*arg),
        _ => {}
    }
}

fn push_template_children(arena: &AstArena, parts: Range, pending: &mut Pending) {
    for part in arena.template_parts(parts).iter().rev() {
        if let TemplatePart::Expr(e) = part {
            pending.push(*e);
        }
    }
}

#[derive(Clone, Copy)]
enum ScanTask {
    Stmt(StmtId),
    Expr(ExprId),
    Pat(PatId),
    Function(FnId),
    FunctionBody(FnId),
    Class(ClassId),
    ClassElem(ClassId, usize),
    StmtList { range: Range, next: u32 },
    CaseList { cases: Range, index: u32 },
    CatchBody { param: PatId, body: StmtId },
    EnterLoop,
    LeaveLoop,
}

const _: () = assert!(core::mem::size_of::<ScanTask>() <= 16);

pub(crate) struct BodyScanner<'a> {
    tracker: &'a mut dyn Visit,
    max_pos: u32,
    eval_atom: Atom,
    needs_expr: bool,
    tasks: SmallVec<[ScanTask; 8]>,
}

impl<'a> BodyScanner<'a> {
    pub(crate) fn new(tracker: &'a mut dyn Visit, max_pos: u32, eval_atom: Atom) -> Self {
        let needs_expr = tracker.needs_expr();
        Self {
            tracker,
            max_pos,
            eval_atom,
            needs_expr,
            tasks: SmallVec::new(),
        }
    }

    #[inline(never)]
    fn push_task(&mut self, task: ScanTask) {
        self.tasks.push(task);
    }

    #[inline(never)]
    #[optimize(size)]
    fn drain(&mut self, arena: &AstArena) {
        while let Some(task) = self.tasks.pop() {
            self.step(arena, task);
        }
    }

    fn run(&mut self, arena: &AstArena, task: ScanTask) {
        self.step(arena, task);
        self.drain(arena);
    }
}

impl AstVisitor for BodyScanner<'_> {
    fn visit_stmt(&mut self, arena: &AstArena, id: StmtId) {
        self.run(arena, ScanTask::Stmt(id));
    }

    fn visit_expr(&mut self, arena: &AstArena, id: ExprId) {
        self.run(arena, ScanTask::Expr(id));
    }

    fn visit_pat(&mut self, arena: &AstArena, id: PatId) {
        self.run(arena, ScanTask::Pat(id));
    }

    fn visit_function(&mut self, arena: &AstArena, id: FnId) {
        self.run(arena, ScanTask::Function(id));
    }

    fn visit_class(&mut self, arena: &AstArena, id: ClassId) {
        self.run(arena, ScanTask::Class(id));
    }
}

impl BodyScanner<'_> {
    #[optimize(size)]
    fn step(&mut self, arena: &AstArena, task: ScanTask) {
        match task {
            ScanTask::Stmt(id) => self.step_stmt(arena, id),
            ScanTask::Expr(id) => self.expr_loop(arena, id),
            ScanTask::Pat(id) => self.step_pat(arena, id),
            ScanTask::Function(id) => self.step_function(arena, id),
            ScanTask::FunctionBody(id) => self.push_function_body(arena, id),
            ScanTask::Class(id) => self.step_class(arena, id),
            ScanTask::ClassElem(class, index) => self.step_class_elem(arena, class, index),
            ScanTask::StmtList { range, next } => self.step_stmt_list(arena, range, next),
            ScanTask::CaseList { cases, index } => self.step_case_list(arena, cases, index),
            ScanTask::CatchBody { param, body } => {
                self.tracker.catch_param(arena, param);
                self.push_task(ScanTask::Stmt(body));
                if !param.is_none() && !matches!(arena.pat(param).kind, PatKind::Ident(_)) {
                    self.push_task(ScanTask::Pat(param));
                }
            }
            ScanTask::EnterLoop => self.tracker.enter_loop(),
            ScanTask::LeaveLoop => self.tracker.leave_loop(),
        }
    }

    #[optimize(size)]
    fn step_stmt(&mut self, arena: &AstArena, id: StmtId) {
        if id.is_none() {
            return;
        }
        let node = arena.stmt(id);
        if node.span.start >= self.max_pos {
            return;
        }
        match &node.kind {
            StmtKind::Block { body } => {
                if body.len != 0 {
                    self.push_task(ScanTask::StmtList {
                        range: *body,
                        next: 0,
                    });
                }
            }
            StmtKind::Empty | StmtKind::Break { .. } | StmtKind::Continue { .. } => {}
            StmtKind::Debugger => {}
            StmtKind::Expr { expr } => self.expr_loop(arena, *expr),
            StmtKind::VarDecl { kind, decls } => self.declarators(arena, *kind, *decls),
            StmtKind::If {
                test,
                consequent,
                alternate,
            } => {
                if !alternate.is_none() {
                    self.push_task(ScanTask::Stmt(*alternate));
                }
                self.push_task(ScanTask::Stmt(*consequent));
                self.expr_loop(arena, *test);
            }
            StmtKind::For {
                init,
                test,
                update,
                body,
            } => {
                self.push_task(ScanTask::LeaveLoop);
                self.push_task(ScanTask::Stmt(*body));
                if !update.is_none() {
                    self.push_task(ScanTask::Expr(*update));
                }
                if !test.is_none() {
                    self.push_task(ScanTask::Expr(*test));
                }
                self.push_task(ScanTask::EnterLoop);
                self.for_init(arena, init);
            }
            StmtKind::ForIn { left, right, body }
            | StmtKind::ForOf {
                left, right, body, ..
            } => {
                self.push_task(ScanTask::LeaveLoop);
                self.push_task(ScanTask::Stmt(*body));
                self.push_task(ScanTask::EnterLoop);
                self.push_task(ScanTask::Expr(*right));
                self.head(arena, left);
            }
            StmtKind::While { test, body } => {
                self.push_task(ScanTask::LeaveLoop);
                self.push_task(ScanTask::Stmt(*body));
                self.tracker.enter_loop();
                self.expr_loop(arena, *test);
            }
            StmtKind::DoWhile { body, test } => {
                self.push_task(ScanTask::LeaveLoop);
                self.push_task(ScanTask::Expr(*test));
                self.push_task(ScanTask::Stmt(*body));
                self.tracker.enter_loop();
            }
            StmtKind::Switch {
                discriminant,
                cases,
            } => {
                if cases.len != 0 {
                    self.push_task(ScanTask::CaseList {
                        cases: *cases,
                        index: 0,
                    });
                }
                self.expr_loop(arena, *discriminant);
            }
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => {
                if !finalizer.is_none() {
                    self.push_task(ScanTask::Stmt(*finalizer));
                }
                if let Some(clause) = handler {
                    self.push_task(ScanTask::CatchBody {
                        param: clause.param,
                        body: clause.body,
                    });
                }
                self.push_task(ScanTask::Stmt(*block));
            }
            StmtKind::Throw { arg } | StmtKind::Return { arg } => {
                if !arg.is_none() {
                    self.expr_loop(arena, *arg);
                }
            }
            StmtKind::With { object, body } => {
                self.tracker.with_statement();
                self.push_task(ScanTask::Stmt(*body));
                self.expr_loop(arena, *object);
            }
            StmtKind::Labeled { .. } => self.push_labeled(arena, id),
            StmtKind::FunctionDecl { func } => self.step_function(arena, *func),
            StmtKind::ClassDecl { class } => self.step_class(arena, *class),
        }
    }

    fn expr_loop(&mut self, arena: &AstArena, root: ExprId) {
        let mut pending: Pending = smallvec![root];
        while let Some(id) = pending.pop() {
            if id.is_none() {
                continue;
            }
            let node = arena.expr(id);
            if node.span.start >= self.max_pos {
                continue;
            }
            if self.needs_expr {
                self.tracker.expr(arena, id);
            }
            match &node.kind {
                ExprKind::Number(_)
                | ExprKind::BigInt(_)
                | ExprKind::String(_)
                | ExprKind::RegExp { .. }
                | ExprKind::Boolean(_)
                | ExprKind::Null
                | ExprKind::This
                | ExprKind::Super
                | ExprKind::PrivateName(_)
                | ExprKind::MetaProperty { .. }
                | ExprKind::ConstArray(_) => {}
                ExprKind::Identifier(atom) => {
                    self.tracker.identifier(*atom, node.span.start);
                }
                ExprKind::Member {
                    object, property, ..
                } => {
                    if let MemberProp::Expr(key) = property {
                        pending.push(*key);
                    }
                    pending.push(*object);
                }
                ExprKind::Binary { left, right, .. }
                | ExprKind::Logical { left, right, .. }
                | ExprKind::Assign {
                    target: left,
                    value: right,
                    ..
                } => {
                    pending.push(*right);
                    pending.push(*left);
                }
                ExprKind::Unary { arg, .. }
                | ExprKind::Update { arg, .. }
                | ExprKind::Paren { inner: arg }
                | ExprKind::Spread { arg }
                | ExprKind::Await { arg } => pending.push(*arg),
                ExprKind::Call { callee, args, .. } => {
                    let inner = unwrap_paren(arena, *callee);
                    let is_eval = matches!(
                        arena.expr(inner).kind,
                        ExprKind::Identifier(a) if a == self.eval_atom
                    );
                    if is_eval {
                        self.tracker.eval_call(node.span.start);
                    }
                    for &arg in arena.expr_items(*args).iter().rev() {
                        pending.push(arg);
                    }
                    pending.push(*callee);
                }
                ExprKind::Object { props } => self.object_props(arena, *props, &mut pending),
                ExprKind::Function(func) | ExprKind::Arrow(func) => {
                    self.push_task(ScanTask::Function(*func));
                }
                ExprKind::Class(class) => self.push_task(ScanTask::Class(*class)),
                _ => push_expr_children(arena, id, &mut pending),
            }
        }
    }

    #[inline(never)]
    #[optimize(size)]
    fn step_pat(&mut self, arena: &AstArena, id: PatId) {
        if id.is_none() {
            return;
        }
        match &arena.pat(id).kind {
            PatKind::Ident(_) => {}
            PatKind::Array { elems } => {
                for &elem in arena.pat_items(*elems).iter().rev() {
                    if !elem.is_none() {
                        self.push_task(ScanTask::Pat(elem));
                    }
                }
            }
            PatKind::Object { props } => {
                for prop in arena.pat_props(*props).iter().rev() {
                    match prop {
                        PatProp::KeyValue { key, value } => {
                            self.push_task(ScanTask::Pat(*value));
                            self.push_prop_key(key);
                        }
                        PatProp::Shorthand { init, .. } => {
                            if !init.is_none() {
                                self.push_task(ScanTask::Expr(*init));
                            }
                        }
                        PatProp::Rest(inner) => self.push_task(ScanTask::Pat(*inner)),
                    }
                }
            }
            PatKind::Default { pat, init } => {
                self.push_task(ScanTask::Expr(*init));
                self.push_task(ScanTask::Pat(*pat));
            }
            PatKind::Rest(inner) => self.push_task(ScanTask::Pat(*inner)),
        }
    }

    #[optimize(size)]
    fn step_function(&mut self, arena: &AstArena, id: FnId) {
        self.tracker.closure();
        let func = &arena.functions[id.0 as usize];
        if func.span.start >= self.max_pos {
            return;
        }
        if func.lazy.has(LazyBits::DYNAMIC) {
            self.push_function_body(arena, id);
            return;
        }
        if func.lazy.has(LazyBits::NO_REFS) {
            if !func.lazy.has(LazyBits::PREPARSED) {
                self.push_function_body(arena, id);
                return;
            }
            // A `NO_REFS` preparse skipped collecting free names, so treat the function as
            // potentially reading every tracked binding at its position.
            self.tracker.eval_call(func.span.start);
            return;
        }
        for &atom in arena.names(func.free_refs) {
            self.tracker.identifier(atom, func.span.start);
        }
    }

    #[optimize(size)]
    fn push_function_body(&mut self, arena: &AstArena, id: FnId) {
        let func = &arena.functions[id.0 as usize];
        match func.body(arena) {
            FunctionBody::Expr(expr) => self.push_task(ScanTask::Expr(expr)),
            FunctionBody::Stmts { range, .. } if range.len != 0 => {
                self.push_task(ScanTask::StmtList { range, next: 0 });
            }
            _ => {}
        }

        for &param in arena.pat_items(func.params).iter().rev() {
            if !param.is_none() && !matches!(arena.pat(param).kind, PatKind::Ident(_)) {
                self.push_task(ScanTask::Pat(param));
            }
        }
    }

    #[inline(never)]
    #[optimize(size)]
    fn step_class(&mut self, arena: &AstArena, id: ClassId) {
        self.tracker.closure();
        let class = &arena.classes[id.0 as usize];
        let elems = arena.class_elems(class.elems);
        for index in (0..elems.len()).rev() {
            self.push_task(ScanTask::ClassElem(id, index));
        }
        if !class.heritage.is_none() {
            self.push_task(ScanTask::Expr(class.heritage));
        }
    }

    #[inline(never)]
    #[optimize(size)]
    fn step_class_elem(&mut self, arena: &AstArena, id: ClassId, index: usize) {
        let class = &arena.classes[id.0 as usize];
        let Some(elem) = arena.class_elems(class.elems).get(index) else {
            return;
        };
        match elem {
            ClassElementAst::Method { key, func, .. } => {
                self.push_task(ScanTask::Function(*func));
                self.push_prop_key(key);
            }
            ClassElementAst::Field { key, value, .. } => {
                if !value.is_none() {
                    self.push_task(ScanTask::Expr(*value));
                }
                self.push_prop_key(key);
            }
            ClassElementAst::StaticBlock { body, .. } => {
                if body.len != 0 {
                    self.push_task(ScanTask::StmtList {
                        range: *body,
                        next: 0,
                    });
                }
            }
        }
    }

    fn push_prop_key(&mut self, key: &PropKey) {
        if let PropKey::Computed(expr) = key {
            self.push_task(ScanTask::Expr(*expr));
        }
    }
}

impl BodyScanner<'_> {
    #[optimize(size)]
    fn declarators(&mut self, arena: &AstArena, kind: VarKind, decls: Range) {
        for decl in arena.declarators(decls) {
            self.tracker.declarator(arena, kind, decl);
        }
        for decl in arena.declarators(decls).iter().rev() {
            if !decl.init.is_none() {
                self.push_task(ScanTask::Expr(decl.init));
            }
            if !decl.pat.is_none() && !matches!(arena.pat(decl.pat).kind, PatKind::Ident(_)) {
                self.push_task(ScanTask::Pat(decl.pat));
            }
        }
    }

    fn for_init(&mut self, arena: &AstArena, init: &ForInit) {
        match init {
            ForInit::None => {}
            ForInit::Expr(expr) => self.expr_loop(arena, *expr),
            ForInit::Var(kind, decls) => self.declarators(arena, *kind, *decls),
        }
    }

    // Processes expression and empty statements inline so flat statement lists
    // avoid pushing and popping `ScanTask::StmtList` on every item.
    #[optimize(size)]
    fn step_stmt_list(&mut self, arena: &AstArena, range: Range, next: u32) {
        let stmts = arena.stmt_items(range);
        let mut index = next as usize;
        while let Some(&stmt) = stmts.get(index) {
            index += 1;
            if stmt.is_none() {
                continue;
            }
            let node = arena.stmt(stmt);
            if node.span.start >= self.max_pos {
                continue;
            }
            let base = self.tasks.len();
            match &node.kind {
                StmtKind::Empty
                | StmtKind::Break { .. }
                | StmtKind::Continue { .. }
                | StmtKind::Debugger => continue,
                StmtKind::Expr { expr } => self.expr_loop(arena, *expr),
                StmtKind::Throw { arg } | StmtKind::Return { arg } => {
                    if !arg.is_none() {
                        self.expr_loop(arena, *arg);
                    }
                }
                _ => {
                    if index < stmts.len() {
                        self.push_task(ScanTask::StmtList {
                            range,
                            next: index as u32,
                        });
                    }
                    self.step_stmt(arena, stmt);
                    return;
                }
            }
            if self.tasks.len() != base {
                if index < stmts.len() {
                    self.tasks.insert(
                        base,
                        ScanTask::StmtList {
                            range,
                            next: index as u32,
                        },
                    );
                }
                return;
            }
        }
    }

    #[inline(never)]
    #[optimize(size)]
    fn step_case_list(&mut self, arena: &AstArena, cases: Range, index: u32) {
        let list = arena.cases(cases);
        let Some(case) = list.get(index as usize) else {
            return;
        };
        if (index as usize) + 1 < list.len() {
            self.push_task(ScanTask::CaseList {
                cases,
                index: index + 1,
            });
        }
        if case.consequent.len != 0 {
            self.push_task(ScanTask::StmtList {
                range: case.consequent,
                next: 0,
            });
        }
        if !case.test.is_none() {
            self.push_task(ScanTask::Expr(case.test));
        }
    }

    #[optimize(size)]
    fn push_labeled(&mut self, arena: &AstArena, first: StmtId) {
        let mut cur = first;
        loop {
            if cur.is_none() {
                return;
            }
            let node = arena.stmt(cur);
            if node.span.start >= self.max_pos {
                return;
            }
            let StmtKind::Labeled { body, .. } = node.kind else {
                self.step_stmt(arena, cur);
                return;
            };
            cur = body;
        }
    }

    #[optimize(size)]
    fn head(&mut self, arena: &AstArena, head: &ForHead) {
        self.tracker.loop_head(arena, head);
        match head {
            ForHead::Var(_, decls) => {
                for decl in arena.declarators(*decls).iter().rev() {
                    if !decl.pat.is_none() && !matches!(arena.pat(decl.pat).kind, PatKind::Ident(_))
                    {
                        self.push_task(ScanTask::Pat(decl.pat));
                    }
                    if !decl.init.is_none() {
                        self.push_task(ScanTask::Expr(decl.init));
                    }
                }
            }
            ForHead::Expr(e) => self.push_task(ScanTask::Expr(*e)),
        }
    }

    fn object_props(&mut self, arena: &AstArena, props: Range, pending: &mut Pending) {
        for prop_id in arena.prop_items(props).iter().rev() {
            match &arena.props[prop_id.0 as usize] {
                PropAst::Init { key, value, .. } => {
                    pending.push(*value);
                    if let PropKey::Computed(e) = key {
                        pending.push(*e);
                    }
                }
                PropAst::Method { key, func, .. } => {
                    self.push_task(ScanTask::Function(*func));
                    if let PropKey::Computed(e) = key {
                        pending.push(*e);
                    }
                }
                PropAst::Spread { arg } => pending.push(*arg),
                PropAst::CoverInitialized { name, init } => {
                    // The name has no position of its own, and nothing stands between the two.
                    self.tracker.identifier(*name, arena.expr(*init).span.start);
                    pending.push(*init);
                }
            }
        }
    }
}

/// Shows `visitor` the parameters and the body of a function.
/// The function itself does not count as a closure.
pub(crate) fn visit_function(arena: &AstArena, id: FnId, eval_atom: Atom, visitor: &mut dyn Visit) {
    let mut scanner = BodyScanner::new(visitor, u32::MAX, eval_atom);
    scanner.run(arena, ScanTask::FunctionBody(id));
}

pub(crate) fn visit_expr(arena: &AstArena, expr: ExprId, eval_atom: Atom, visitor: &mut dyn Visit) {
    let mut scanner = BodyScanner::new(visitor, u32::MAX, eval_atom);
    scanner.run(arena, ScanTask::Expr(expr));
}

pub(crate) fn visit_stmt(arena: &AstArena, stmt: StmtId, eval_atom: Atom, visitor: &mut dyn Visit) {
    if stmt.is_none() {
        return;
    }
    if matches!(
        arena.stmt(stmt).kind,
        StmtKind::Empty | StmtKind::Break { .. } | StmtKind::Continue { .. } | StmtKind::Debugger
    ) {
        return;
    }
    let mut scanner = BodyScanner::new(visitor, u32::MAX, eval_atom);
    scanner.run(arena, ScanTask::Stmt(stmt));
}

/// Facts about the references and values of a function.
pub(crate) struct Facts {
    pub(crate) uses: Option<FxHashMap<Atom, u64>>,
    pub(crate) kinds: Option<FxHashMap<Atom, Fact>>,
    names: Option<Vec<Atom>>,
    closures: bool,
    pub(crate) collector: Option<Collector>,
    eval_atom: Atom,
    depth: u32,
}

pub(crate) struct Collector {
    pub(crate) facts: FxHashMap<Atom, Fact>,
    pub(crate) writes: Vec<(Atom, ExprId)>,
    pub(crate) unknown: SmallVec<[Atom; 8]>,
    pub(crate) has_with: bool,
}

impl Collector {
    fn new(arguments: Atom) -> Self {
        Self {
            facts: FxHashMap::default(),
            writes: Vec::new(),
            unknown: smallvec![arguments],
            has_with: false,
        }
    }

    fn unknown_pattern(&mut self, arena: &AstArena, pat: PatId) {
        let mut names = NameList::new();
        pattern_names(arena, pat, &mut names);
        for (atom, _) in names {
            self.facts.entry(atom).or_insert(Fact::VARIABLE);
            self.unknown.push(atom);
        }
    }
}

impl Facts {
    fn empty(eval_atom: Atom) -> Self {
        Self {
            uses: None,
            kinds: None,
            names: None,
            closures: false,
            collector: None,
            eval_atom,
            depth: 0,
        }
    }

    fn function(
        arena: &AstArena,
        id: FnId,
        eval_atom: Atom,
        arguments: Atom,
        tracked: Option<&[(Atom, BindingKind)]>,
    ) -> Self {
        let func = &arena.functions[id.0 as usize];
        let mut collector = Collector::new(arguments);
        for &param in arena.pat_items(func.params) {
            match arena.pat(param).kind {
                PatKind::Ident(atom) => {
                    collector.facts.insert(atom, Fact::PARAMETER);
                }
                _ => collector.unknown_pattern(arena, param),
            }
        }
        let mut facts = Self::empty(eval_atom);
        facts.uses = tracked.map(|variables| {
            variables
                .iter()
                .map(|&(atom, _)| (atom, 0))
                .collect::<FxHashMap<Atom, u64>>()
        });
        facts.collector = Some(collector);
        facts
    }
}

impl Visit for Facts {
    fn needs_expr(&self) -> bool {
        true
    }

    fn identifier(&mut self, atom: Atom, _start: u32) {
        let depth = self.depth.min(8);
        if let Some(uses) = &mut self.uses
            && let Some(weight) = uses.get_mut(&atom)
        {
            *weight += 1 << (3 * depth);
        }
        if let Some(names) = &mut self.names {
            names.push(atom);
        }
    }

    fn eval_call(&mut self, _start: u32) {
        self.closures = true;
    }

    fn expr(&mut self, arena: &AstArena, id: ExprId) {
        let eval_atom = self.eval_atom;
        let Some(collector) = &mut self.collector else {
            return;
        };
        let (target, value) = match arena.expr(id).kind {
            ExprKind::Assign { op, target, value } => match compound_binary(op) {
                Some(_) => (target, id),
                None => (target, value),
            },
            ExprKind::Update { arg, .. } => (arg, id),
            _ => return,
        };
        let target = unwrap_paren(arena, target);
        match arena.expr(target).kind {
            ExprKind::Identifier(atom) => collector.writes.push((atom, value)),
            ExprKind::Array { .. } | ExprKind::Object { .. } => {
                let names = names_in(arena, target, eval_atom);
                collector.unknown.extend(names);
            }
            _ => {}
        }
    }

    fn declarator(&mut self, arena: &AstArena, kind: VarKind, decl: &VarDeclarator) {
        let Some(collector) = &mut self.collector else {
            return;
        };
        let PatKind::Ident(atom) = arena.pat(decl.pat).kind else {
            collector.unknown_pattern(arena, decl.pat);
            return;
        };
        let fact = collector.facts.entry(atom).or_insert(Fact::VARIABLE);
        if !decl.init.is_none() {
            collector.writes.push((atom, decl.init));
        } else if kind != VarKind::Var {
            fact.kind = fact.kind.max(Kind::Plain);
        }
    }

    fn loop_head(&mut self, arena: &AstArena, head: &ForHead) {
        let eval_atom = self.eval_atom;
        let Some(collector) = &mut self.collector else {
            return;
        };
        match head {
            ForHead::Var(_, decls) => {
                for decl in arena.declarators(*decls) {
                    collector.unknown_pattern(arena, decl.pat);
                }
            }
            ForHead::Expr(target) => {
                let names = names_in(arena, *target, eval_atom);
                collector.unknown.extend(names);
            }
        }
    }

    fn catch_param(&mut self, arena: &AstArena, param: PatId) {
        if let Some(collector) = &mut self.collector {
            collector.unknown_pattern(arena, param);
        }
    }

    fn with_statement(&mut self) {
        if let Some(collector) = &mut self.collector {
            collector.has_with = true;
        }
    }

    fn closure(&mut self) {
        self.closures = true;
    }

    fn enter_loop(&mut self) {
        self.depth += 1;
    }

    fn leave_loop(&mut self) {
        self.depth -= 1;
    }
}

/// Walks function `id`, including its parameters, for its uses and local facts.
pub(crate) fn function_facts(
    arena: &AstArena,
    id: FnId,
    eval_atom: Atom,
    arguments: Atom,
    tracked: Option<&[(Atom, BindingKind)]>,
) -> Facts {
    let mut facts = Facts::function(arena, id, eval_atom, arguments, tracked);
    visit_function(arena, id, eval_atom, &mut facts);
    facts
}

/// Lists the identifiers that `expr` refers to, including inside nested functions.
pub(crate) fn names_in(arena: &AstArena, expr: ExprId, eval_atom: Atom) -> Vec<Atom> {
    let mut facts = Facts::empty(eval_atom);
    facts.names = Some(Vec::new());
    visit_expr(arena, expr, eval_atom, &mut facts);
    facts.names.unwrap_or_default()
}

/// Whether `expr` contains a function, class or direct eval call.
pub(crate) fn makes_closures(arena: &AstArena, expr: ExprId, eval_atom: Atom) -> bool {
    let mut facts = Facts::empty(eval_atom);
    visit_expr(arena, expr, eval_atom, &mut facts);
    facts.closures
}
