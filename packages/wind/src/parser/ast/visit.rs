// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Generic read-only AST visitor and default recursive walkers over `AstArena`.

use smallvec::SmallVec;

use super::{
    ArrayElem, AstArena, ClassElementAst, ClassId, ExprId, ExprKind, FnId, ForHead, ForInit,
    LazyBits, MemberProp, PatId, PatKind, PatProp, PropAst, PropKey, Range, StmtId, StmtKind,
    TemplatePart, VarDeclarator,
};

/// Read-only visitor over arena-allocated AST nodes. Override only the hooks needed and call the
/// corresponding `walk_*` helper to descend into children.
pub trait AstVisitor {
    /// Called around each list of statements, declarators, properties or template parts, so a
    /// visitor that limits its depth can count the list as a level.
    fn enter_list(&mut self) {}

    fn leave_list(&mut self) {}

    fn visit_stmt(&mut self, arena: &AstArena, id: StmtId) {
        let mut v = self;
        walk_stmt(&mut v, arena, id);
    }

    fn visit_expr(&mut self, arena: &AstArena, id: ExprId) {
        let mut v = self;
        walk_expr(&mut v, arena, id);
    }

    /// Called for each call node in a member or call chain after its callee has been visited.
    fn visit_call_link(&mut self, arena: &AstArena, _callee: ExprId, args: Range) {
        let mut v = self;
        walk_exprs(&mut v, arena, args);
    }

    fn visit_pat(&mut self, arena: &AstArena, id: PatId) {
        let mut v = self;
        walk_pat(&mut v, arena, id);
    }

    fn visit_function(&mut self, arena: &AstArena, id: FnId) {
        let mut v = self;
        walk_function(&mut v, arena, id);
    }

    fn visit_class(&mut self, arena: &AstArena, id: ClassId) {
        let mut v = self;
        walk_class(&mut v, arena, id);
    }

    fn visit_prop_key(&mut self, arena: &AstArena, key: &PropKey) {
        let mut v = self;
        walk_prop_key(&mut v, arena, key);
    }

    fn visit_for_init(&mut self, arena: &AstArena, init: &ForInit) {
        let mut v = self;
        walk_for_init(&mut v, arena, init);
    }

    fn visit_for_head(&mut self, arena: &AstArena, head: &ForHead) {
        let mut v = self;
        walk_for_head(&mut v, arena, head);
    }

    fn visit_declarator(&mut self, arena: &AstArena, decl: &VarDeclarator) {
        let mut v = self;
        walk_declarator(&mut v, arena, decl);
    }
}

pub fn walk_stmts(v: &mut dyn AstVisitor, arena: &AstArena, range: Range) {
    v.enter_list();
    for &stmt in arena.stmt_items(range) {
        v.visit_stmt(arena, stmt);
    }
    v.leave_list();
}

pub fn walk_exprs(v: &mut dyn AstVisitor, arena: &AstArena, range: Range) {
    for &expr in arena.expr_items(range) {
        v.visit_expr(arena, expr);
    }
}

pub fn walk_declarators(v: &mut dyn AstVisitor, arena: &AstArena, range: Range) {
    v.enter_list();
    for decl in arena.declarators(range) {
        v.visit_declarator(arena, decl);
    }
    v.leave_list();
}

pub fn walk_declarator(v: &mut dyn AstVisitor, arena: &AstArena, decl: &VarDeclarator) {
    v.visit_pat(arena, decl.pat);
    if !decl.init.is_none() {
        v.visit_expr(arena, decl.init);
    }
}

pub fn walk_prop_key(v: &mut dyn AstVisitor, arena: &AstArena, key: &PropKey) {
    if let PropKey::Computed(expr) = key {
        v.visit_expr(arena, *expr);
    }
}

pub fn walk_for_init(v: &mut dyn AstVisitor, arena: &AstArena, init: &ForInit) {
    match init {
        ForInit::None => {}
        ForInit::Expr(expr) => v.visit_expr(arena, *expr),
        ForInit::Var(_, decls) => walk_declarators(v, arena, *decls),
    }
}

pub fn walk_for_head(v: &mut dyn AstVisitor, arena: &AstArena, head: &ForHead) {
    match head {
        ForHead::Expr(expr) => v.visit_expr(arena, *expr),
        ForHead::Var(_, decls) => walk_declarators(v, arena, *decls),
    }
}

#[optimize(size)]
pub fn walk_stmt(v: &mut dyn AstVisitor, arena: &AstArena, id: StmtId) {
    if id.is_none() {
        return;
    }
    match &arena.stmt(id).kind {
        StmtKind::Block { body } => walk_stmts(v, arena, *body),
        StmtKind::Empty
        | StmtKind::Break { .. }
        | StmtKind::Continue { .. }
        | StmtKind::Debugger => {}
        StmtKind::Expr { expr } => v.visit_expr(arena, *expr),
        StmtKind::VarDecl { decls, .. } => walk_declarators(v, arena, *decls),
        StmtKind::If { .. } => {
            let mut cursor = id;
            while let StmtKind::If {
                test,
                consequent,
                alternate,
            } = &arena.stmt(cursor).kind
            {
                let (test, consequent, alternate) = (*test, *consequent, *alternate);
                v.visit_expr(arena, test);
                v.visit_stmt(arena, consequent);
                if alternate.is_none() {
                    break;
                }
                if matches!(arena.stmt(alternate).kind, StmtKind::If { .. }) {
                    cursor = alternate;
                    continue;
                }
                v.visit_stmt(arena, alternate);
                break;
            }
        }
        StmtKind::For {
            init,
            test,
            update,
            body,
        } => {
            v.visit_for_init(arena, init);
            if !test.is_none() {
                v.visit_expr(arena, *test);
            }
            if !update.is_none() {
                v.visit_expr(arena, *update);
            }
            v.visit_stmt(arena, *body);
        }
        StmtKind::ForIn { left, right, body }
        | StmtKind::ForOf {
            left, right, body, ..
        } => {
            v.visit_for_head(arena, left);
            v.visit_expr(arena, *right);
            v.visit_stmt(arena, *body);
        }
        StmtKind::While { test, body } => {
            v.visit_expr(arena, *test);
            v.visit_stmt(arena, *body);
        }
        StmtKind::DoWhile { body, test } => {
            v.visit_stmt(arena, *body);
            v.visit_expr(arena, *test);
        }
        StmtKind::Switch {
            discriminant,
            cases,
        } => {
            v.visit_expr(arena, *discriminant);
            for case in arena.cases(*cases) {
                if !case.test.is_none() {
                    v.visit_expr(arena, case.test);
                }
                walk_stmts(v, arena, case.consequent);
            }
        }
        StmtKind::Try {
            block,
            handler,
            finalizer,
        } => {
            v.visit_stmt(arena, *block);
            if let Some(catch) = handler {
                if !catch.param.is_none() {
                    v.visit_pat(arena, catch.param);
                }
                v.visit_stmt(arena, catch.body);
            }
            v.visit_stmt(arena, *finalizer);
        }
        StmtKind::Throw { arg } | StmtKind::Return { arg } => {
            if !arg.is_none() {
                v.visit_expr(arena, *arg);
            }
        }
        StmtKind::With { object, body } => {
            v.visit_expr(arena, *object);
            v.visit_stmt(arena, *body);
        }
        StmtKind::Labeled { .. } => {
            let mut cursor = id;
            while let StmtKind::Labeled { body, .. } = &arena.stmt(cursor).kind {
                cursor = *body;
            }
            if !cursor.is_none() {
                v.visit_stmt(arena, cursor);
            }
        }
        StmtKind::FunctionDecl { func } => v.visit_function(arena, *func),
        StmtKind::ClassDecl { class } => v.visit_class(arena, *class),
    }
}

#[optimize(size)]
pub fn walk_expr(v: &mut dyn AstVisitor, arena: &AstArena, id: ExprId) {
    if id.is_none() {
        return;
    }
    match &arena.expr(id).kind {
        ExprKind::Number(_)
        | ExprKind::BigInt(_)
        | ExprKind::String(_)
        | ExprKind::RegExp { .. }
        | ExprKind::Boolean(_)
        | ExprKind::Null
        | ExprKind::This
        | ExprKind::Super
        | ExprKind::Identifier(_)
        | ExprKind::PrivateName(_)
        | ExprKind::MetaProperty { .. }
        | ExprKind::ConstArray(_) => {}
        ExprKind::Array { elems } => {
            for elem in arena.array_elems(*elems) {
                if let ArrayElem::Expr(expr) = elem {
                    v.visit_expr(arena, *expr);
                }
            }
        }
        ExprKind::Object { props } => {
            v.enter_list();
            for &prop_id in arena.prop_items(*props) {
                if let Some(prop) = arena.props.get(prop_id.0 as usize) {
                    walk_prop(v, arena, prop);
                }
            }
            v.leave_list();
        }
        ExprKind::Template { parts } => walk_template(v, arena, *parts),
        ExprKind::TaggedTemplate { tag, parts } => {
            v.visit_expr(arena, *tag);
            walk_template(v, arena, *parts);
        }
        ExprKind::Function(func) | ExprKind::Arrow(func) => v.visit_function(arena, *func),
        ExprKind::Class(class) => v.visit_class(arena, *class),
        ExprKind::Unary { .. } => {
            let mut cursor = id;
            while let ExprKind::Unary { arg, .. } = &arena.expr(cursor).kind {
                cursor = *arg;
            }
            v.visit_expr(arena, cursor);
        }
        ExprKind::Update { arg, .. } | ExprKind::Spread { arg } | ExprKind::Await { arg } => {
            v.visit_expr(arena, *arg)
        }
        ExprKind::Yield { arg, .. } => {
            if !arg.is_none() {
                v.visit_expr(arena, *arg);
            }
        }
        ExprKind::Binary { left, right, .. } | ExprKind::Logical { left, right, .. } => {
            let chained = |expr: ExprId| {
                !expr.is_none()
                    && matches!(
                        arena.expr(expr).kind,
                        ExprKind::Binary { .. } | ExprKind::Logical { .. }
                    )
            };
            if chained(*left) || chained(*right) {
                walk_binary_chain(v, arena, id);
            } else {
                v.visit_expr(arena, *left);
                v.visit_expr(arena, *right);
            }
        }
        ExprKind::Assign { target, value, .. } => {
            v.visit_expr(arena, *target);
            v.visit_expr(arena, *value);
        }
        ExprKind::Conditional { .. } => {
            let mut cursor = id;
            while let ExprKind::Conditional {
                test,
                consequent,
                alternate,
            } = &arena.expr(cursor).kind
            {
                let (test, consequent, alternate) = (*test, *consequent, *alternate);
                v.visit_expr(arena, test);
                v.visit_expr(arena, consequent);
                if alternate.is_none()
                    || !matches!(arena.expr(alternate).kind, ExprKind::Conditional { .. })
                {
                    v.visit_expr(arena, alternate);
                    break;
                }
                cursor = alternate;
            }
        }
        ExprKind::Sequence { items } | ExprKind::ImportCall { args: items } => {
            walk_exprs(v, arena, *items);
        }
        ExprKind::Member {
            object, property, ..
        } => {
            let chained = !object.is_none()
                && matches!(
                    arena.expr(*object).kind,
                    ExprKind::Member { .. } | ExprKind::Call { .. }
                );
            if chained {
                walk_member_call_chain(v, arena, id);
            } else {
                v.visit_expr(arena, *object);
                if let MemberProp::Expr(expr) = property {
                    v.visit_expr(arena, *expr);
                }
            }
        }
        ExprKind::Call { callee, args, .. } => {
            let chained = !callee.is_none()
                && matches!(
                    arena.expr(*callee).kind,
                    ExprKind::Member { .. } | ExprKind::Call { .. }
                );
            if chained {
                walk_member_call_chain(v, arena, id);
            } else {
                v.visit_expr(arena, *callee);
                v.visit_call_link(arena, *callee, *args);
            }
        }
        ExprKind::New { callee, args } => {
            v.visit_expr(arena, *callee);
            walk_exprs(v, arena, *args);
        }
        ExprKind::Paren { inner } => v.visit_expr(arena, *inner),
    }
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn walk_binary_chain(v: &mut dyn AstVisitor, arena: &AstArena, id: ExprId) {
    let mut pending: SmallVec<[ExprId; 8]> = SmallVec::new();
    pending.push(id);
    while let Some(root) = pending.pop() {
        let mut rights: SmallVec<[ExprId; 8]> = SmallVec::new();
        let mut cursor = root;
        while let ExprKind::Binary { left, right, .. } | ExprKind::Logical { left, right, .. } =
            &arena.expr(cursor).kind
        {
            rights.push(*right);
            cursor = *left;
        }
        v.visit_expr(arena, cursor);
        for &right in rights.iter() {
            pending.push(right);
        }
    }
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn walk_member_call_chain(v: &mut dyn AstVisitor, arena: &AstArena, id: ExprId) {
    let mut spine: SmallVec<[ExprId; 8]> = SmallVec::new();
    let mut cursor = id;
    loop {
        match &arena.expr(cursor).kind {
            ExprKind::Member { object, .. } => {
                spine.push(cursor);
                cursor = *object;
            }
            ExprKind::Call { callee, .. } => {
                spine.push(cursor);
                cursor = *callee;
            }
            _ => break,
        }
    }
    v.visit_expr(arena, cursor);
    for &link in spine.iter().rev() {
        match &arena.expr(link).kind {
            ExprKind::Member {
                property: MemberProp::Expr(expr),
                ..
            } => {
                v.visit_expr(arena, *expr);
            }
            ExprKind::Call { callee, args, .. } => {
                v.visit_call_link(arena, *callee, *args);
            }
            _ => {}
        }
    }
}

pub fn walk_template(v: &mut dyn AstVisitor, arena: &AstArena, parts: Range) {
    v.enter_list();
    for part in arena.template_parts(parts) {
        if let TemplatePart::Expr(expr) = part {
            v.visit_expr(arena, *expr);
        }
    }
    v.leave_list();
}

pub fn walk_prop(v: &mut dyn AstVisitor, arena: &AstArena, prop: &PropAst) {
    match prop {
        PropAst::Init { key, value, .. } => {
            v.visit_prop_key(arena, key);
            v.visit_expr(arena, *value);
        }
        PropAst::Method { key, func, .. } => {
            v.visit_prop_key(arena, key);
            v.visit_function(arena, *func);
        }
        PropAst::Spread { arg } => v.visit_expr(arena, *arg),
        PropAst::CoverInitialized { init, .. } => v.visit_expr(arena, *init),
    }
}

pub fn walk_pat(v: &mut dyn AstVisitor, arena: &AstArena, id: PatId) {
    if id.is_none() {
        return;
    }
    match &arena.pat(id).kind {
        PatKind::Ident(_) => {}
        PatKind::Array { elems } => {
            for &elem in arena.pat_items(*elems) {
                if !elem.is_none() {
                    v.visit_pat(arena, elem);
                }
            }
        }
        PatKind::Object { props } => {
            for prop in arena.pat_props(*props) {
                match prop {
                    PatProp::KeyValue { key, value } => {
                        v.visit_prop_key(arena, key);
                        v.visit_pat(arena, *value);
                    }
                    PatProp::Shorthand { init, .. } => {
                        if !init.is_none() {
                            v.visit_expr(arena, *init);
                        }
                    }
                    PatProp::Rest(inner) => v.visit_pat(arena, *inner),
                }
            }
        }
        PatKind::Default { pat, init } => {
            v.visit_pat(arena, *pat);
            v.visit_expr(arena, *init);
        }
        PatKind::Rest(inner) => v.visit_pat(arena, *inner),
    }
}

pub fn walk_function(v: &mut dyn AstVisitor, arena: &AstArena, id: FnId) {
    let Some(func) = arena.functions.get(id.0 as usize) else {
        return;
    };
    // A preparsed function has no statement AST; walking it would silently inspect an
    // empty body instead of reading `FunctionBody::Preparsed`.
    debug_assert!(
        !func.lazy.has(LazyBits::PREPARSED),
        "walk_function called on a preparsed function"
    );
    for &param in arena.pat_items(func.params) {
        v.visit_pat(arena, param);
    }
    if !func.expr_body.is_none() {
        v.visit_expr(arena, func.expr_body);
    } else {
        walk_stmts(v, arena, func.body);
    }
}

pub fn walk_class(v: &mut dyn AstVisitor, arena: &AstArena, id: ClassId) {
    let Some(class) = arena.classes.get(id.0 as usize) else {
        return;
    };
    if !class.heritage.is_none() {
        v.visit_expr(arena, class.heritage);
    }
    for elem in arena.class_elems(class.elems) {
        walk_class_element(v, arena, elem);
    }
}

pub fn walk_class_element(v: &mut dyn AstVisitor, arena: &AstArena, elem: &ClassElementAst) {
    match elem {
        ClassElementAst::Method { key, func, .. } => {
            v.visit_prop_key(arena, key);
            v.visit_function(arena, *func);
        }
        ClassElementAst::Field { key, value, .. } => {
            v.visit_prop_key(arena, key);
            if !value.is_none() {
                v.visit_expr(arena, *value);
            }
        }
        ClassElementAst::StaticBlock { body, .. } => walk_stmts(v, arena, *body),
    }
}

// A trait object is the concrete visitor walkers dispatch through; the reference wrapper lets
// default methods coerce `&mut Self` without a `Sized` bound.
macro_rules! forward_visitor {
    ($($name:ident($($arg:ident: $ty:ty),*);)*) => {
        $(
            fn $name(&mut self $(, $arg: $ty)*) {
                (**self).$name($($arg),*);
            }
        )*
    };
}

impl<T: AstVisitor + ?Sized> AstVisitor for &mut T {
    forward_visitor! {
        enter_list();
        leave_list();
        visit_stmt(arena: &AstArena, id: StmtId);
        visit_expr(arena: &AstArena, id: ExprId);
        visit_call_link(arena: &AstArena, callee: ExprId, args: Range);
        visit_pat(arena: &AstArena, id: PatId);
        visit_function(arena: &AstArena, id: FnId);
        visit_class(arena: &AstArena, id: ClassId);
        visit_prop_key(arena: &AstArena, key: &PropKey);
        visit_for_init(arena: &AstArena, init: &ForInit);
        visit_for_head(arena: &AstArena, head: &ForHead);
        visit_declarator(arena: &AstArena, decl: &VarDeclarator);
    }
}
