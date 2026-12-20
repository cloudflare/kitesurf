// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Two-pass scope resolution, TDZ tracking, and Lua-style upvalue capture.
//! Pass 1 hoists var/function and block lexical bindings with init spans; pass 2
//! resolves identifiers while emitting and chains upvalue descriptors through parents.

use crate::atom::Atom;
use crate::compiler::bytecode::UpvalueDesc;
use crate::error::{ErrorKind, JsError, Span};
use crate::parser::ast::*;

/// Lexical binding category used for TDZ and Annex B decisions.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum BindingKind {
    Var,
    Let,
    Const,
    Class,
    Function,
    Param,
    Catch,
    Arguments,
}

impl BindingKind {
    /// Returns `true` when the binding has a temporal dead zone before init.
    #[inline]
    pub(crate) fn is_lexical(self) -> bool {
        matches!(self, Self::Let | Self::Const | Self::Class | Self::Function)
    }
}

/// One name bound in a function register or a script/module global slot.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Binding {
    pub atom: Atom,
    pub reg: u8,
    pub id: u32,
    pub owner: usize,
    pub kind: BindingKind,
    pub global: bool,
    /// Byte offset where the binding becomes initialized (0 means entry).
    pub init_pos: u32,
    /// True when any syntactic reference occurs before `init_pos`.
    pub needs_tdz: bool,
    /// Set once a nested chunk captures this register.
    pub captured: bool,
}

/// One active lexical scope belonging to a function frame.
#[derive(Clone, Debug)]
pub(crate) struct ScopeFrame {
    pub bindings: Vec<Binding>,
    pub start_reg: u8,
}

impl ScopeFrame {
    pub(crate) fn new(start_reg: u8) -> Self {
        Self {
            bindings: Vec::new(),
            start_reg,
        }
    }

    pub(crate) fn find(&self, atom: Atom) -> Option<Binding> {
        self.bindings.iter().find(|b| b.atom == atom).copied()
    }
}

/// Resolution result for an identifier or `this` reference.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Resolved {
    Local {
        reg: u8,
        kind: BindingKind,
        init_pos: u32,
        needs_tdz: bool,
    },
    Upval {
        index: u16,
        kind: BindingKind,
        init_pos: u32,
        needs_tdz: bool,
    },
    Global,
}

/// Lexical declaration collected by the hoisting pass.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LexDecl {
    pub atom: Atom,
    pub kind: BindingKind,
    pub init_pos: u32,
}

/// Collects identifier names bound by a pattern.
pub(crate) fn pattern_names(arena: &AstArena, pat: PatId, out: &mut Vec<(Atom, Span)>) {
    if pat.is_none() {
        return;
    }
    let node = arena.pat(pat);
    match &node.kind {
        PatKind::Ident(atom) => out.push((*atom, node.span)),
        PatKind::Array { elems } => {
            for &elem in arena.pat_items(*elems) {
                pattern_names(arena, elem, out);
            }
        }
        PatKind::Object { props } => {
            for prop in arena.pat_props(*props) {
                match prop {
                    PatProp::KeyValue { value, .. } => pattern_names(arena, *value, out),
                    PatProp::Shorthand { name, .. } => out.push((*name, node.span)),
                    PatProp::Rest(rest) => pattern_names(arena, *rest, out),
                }
            }
        }
        PatKind::Default { pat, .. } => pattern_names(arena, *pat, out),
        PatKind::Rest(inner) => pattern_names(arena, *inner, out),
    }
}

/// Collects direct block-level lexical declarations.
pub(crate) fn collect_block_lexicals(arena: &AstArena, stmts: &[StmtId]) -> Vec<LexDecl> {
    let mut out = Vec::new();
    for &stmt_id in stmts {
        let stmt = arena.stmt(stmt_id);
        match &stmt.kind {
            StmtKind::VarDecl { kind, decls } if *kind != VarKind::Var => {
                let binding_kind = match kind {
                    VarKind::Const => BindingKind::Const,
                    _ => BindingKind::Let,
                };
                for decl in arena.declarators(*decls) {
                    let init_pos = if decl.init.is_none() {
                        stmt.span.end
                    } else {
                        arena.expr(decl.init).span.end
                    };
                    let mut names = Vec::new();
                    pattern_names(arena, decl.pat, &mut names);
                    for (atom, _) in names {
                        out.push(LexDecl {
                            atom,
                            kind: binding_kind,
                            init_pos,
                        });
                    }
                }
            }
            StmtKind::ClassDecl { class } => {
                let node = &arena.classes[class.0 as usize];
                if let Some(atom) = node.name {
                    out.push(LexDecl {
                        atom,
                        kind: BindingKind::Class,
                        init_pos: node.span.end,
                    });
                }
            }
            StmtKind::FunctionDecl { func } => {
                let node = &arena.functions[func.0 as usize];
                if let Some(atom) = node.name {
                    out.push(LexDecl {
                        atom,
                        kind: BindingKind::Function,
                        init_pos: 0,
                    });
                }
            }
            _ => {}
        }
    }
    out
}

/// Collects `var` and function declarations hoisted to a function root.
pub(crate) fn collect_function_vars(
    arena: &AstArena,
    stmts: &[StmtId],
    sloppy: bool,
) -> Vec<(Atom, BindingKind)> {
    let mut out = Vec::new();
    for &stmt_id in stmts {
        let stmt = arena.stmt(stmt_id);
        if matches!(stmt.kind, StmtKind::FunctionDecl { .. }) {
            if let StmtKind::FunctionDecl { func } = &stmt.kind {
                let node = &arena.functions[func.0 as usize];
                if let Some(atom) = node.name {
                    out.push((atom, BindingKind::Function));
                }
            }
            continue;
        }
        collect_vars_stmt(arena, stmt_id, sloppy, &mut out);
    }
    out
}

fn collect_vars_stmt(
    arena: &AstArena,
    stmt_id: StmtId,
    sloppy: bool,
    out: &mut Vec<(Atom, BindingKind)>,
) {
    let stmt = arena.stmt(stmt_id);
    match &stmt.kind {
        StmtKind::VarDecl {
            kind: VarKind::Var,
            decls,
        } => {
            for decl in arena.declarators(*decls) {
                let mut names = Vec::new();
                pattern_names(arena, decl.pat, &mut names);
                out.extend(names.into_iter().map(|(a, _)| (a, BindingKind::Var)));
            }
        }
        StmtKind::FunctionDecl { func } if sloppy => {
            let node = &arena.functions[func.0 as usize];
            if let Some(atom) = node.name {
                out.push((atom, BindingKind::Var));
            }
        }
        StmtKind::Block { body } => {
            for &child in arena.stmt_items(*body) {
                collect_vars_stmt(arena, child, sloppy, out);
            }
        }
        StmtKind::If {
            consequent,
            alternate,
            ..
        } => {
            collect_vars_stmt(arena, *consequent, sloppy, out);
            if !alternate.is_none() {
                collect_vars_stmt(arena, *alternate, sloppy, out);
            }
        }
        StmtKind::For { init, body, .. } => {
            if let ForInit::Var(VarKind::Var, decls) = init {
                for decl in arena.declarators(*decls) {
                    let mut names = Vec::new();
                    pattern_names(arena, decl.pat, &mut names);
                    out.extend(names.into_iter().map(|(a, _)| (a, BindingKind::Var)));
                }
            }
            collect_vars_stmt(arena, *body, sloppy, out);
        }
        StmtKind::ForIn { left, body, .. } | StmtKind::ForOf { left, body, .. } => {
            if let ForHead::Var(VarKind::Var, decls) = left {
                for decl in arena.declarators(*decls) {
                    let mut names = Vec::new();
                    pattern_names(arena, decl.pat, &mut names);
                    out.extend(names.into_iter().map(|(a, _)| (a, BindingKind::Var)));
                }
            }
            collect_vars_stmt(arena, *body, sloppy, out);
        }
        StmtKind::While { body, .. } | StmtKind::DoWhile { body, .. } => {
            collect_vars_stmt(arena, *body, sloppy, out);
        }
        StmtKind::With { body, .. } | StmtKind::Labeled { body, .. } => {
            collect_vars_stmt(arena, *body, sloppy, out);
        }
        StmtKind::Switch { cases, .. } => {
            for case in arena.cases(*cases) {
                for &child in arena.stmt_items(case.consequent) {
                    collect_vars_stmt(arena, child, sloppy, out);
                }
            }
        }
        StmtKind::Try {
            block,
            handler,
            finalizer,
        } => {
            collect_vars_stmt(arena, *block, sloppy, out);
            if let Some(clause) = handler {
                collect_vars_stmt(arena, clause.body, sloppy, out);
            }
            if !finalizer.is_none() {
                collect_vars_stmt(arena, *finalizer, sloppy, out);
            }
        }
        _ => {}
    }
}

/// Returns the first byte offset where `atom` appears before `limit`.
pub(crate) fn first_ref_before(arena: &AstArena, stmts: &[StmtId], atom: Atom, limit: u32) -> bool {
    let mut finder = RefFinder {
        arena,
        atom,
        limit,
        found: false,
    };
    for &stmt in stmts {
        finder.stmt(stmt);
        if finder.found {
            return true;
        }
    }
    false
}

/// Finds references of a single atom in statement, expression, and pattern trees.
struct RefFinder<'a> {
    arena: &'a AstArena,
    atom: Atom,
    limit: u32,
    found: bool,
}

impl RefFinder<'_> {
    fn hit(&mut self, atom: Atom, span: Span) -> bool {
        if atom == self.atom && span.start < self.limit {
            self.found = true;
        }
        self.found
    }

    fn stmt(&mut self, id: StmtId) {
        if self.found || id.is_none() {
            return;
        }
        let node = self.arena.stmt(id);
        match &node.kind {
            StmtKind::Block { body } => {
                for &s in self.arena.stmt_items(*body) {
                    self.stmt(s);
                }
            }
            StmtKind::Expr { expr } => self.expr(*expr),
            StmtKind::VarDecl { decls, .. } => {
                for d in self.arena.declarators(*decls) {
                    self.pat(d.pat);
                    self.expr(d.init);
                }
            }
            StmtKind::If {
                test,
                consequent,
                alternate,
            } => {
                self.expr(*test);
                self.stmt(*consequent);
                self.stmt(*alternate);
            }
            StmtKind::For {
                init,
                test,
                update,
                body,
            } => {
                match init {
                    ForInit::Expr(e) => self.expr(*e),
                    ForInit::Var(_, decls) => {
                        for d in self.arena.declarators(*decls) {
                            self.pat(d.pat);
                            self.expr(d.init);
                        }
                    }
                    ForInit::None => {}
                }
                self.expr(*test);
                self.expr(*update);
                self.stmt(*body);
            }
            StmtKind::ForIn { left, right, body }
            | StmtKind::ForOf {
                left, right, body, ..
            } => {
                self.head(left);
                self.expr(*right);
                self.stmt(*body);
            }
            StmtKind::While { test, body } => {
                self.expr(*test);
                self.stmt(*body);
            }
            StmtKind::DoWhile { body, test } => {
                self.stmt(*body);
                self.expr(*test);
            }
            StmtKind::Switch {
                discriminant,
                cases,
            } => {
                self.expr(*discriminant);
                for case in self.arena.cases(*cases) {
                    self.expr(case.test);
                    for &s in self.arena.stmt_items(case.consequent) {
                        self.stmt(s);
                    }
                }
            }
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => {
                self.stmt(*block);
                if let Some(clause) = handler {
                    self.pat(clause.param);
                    self.stmt(clause.body);
                }
                self.stmt(*finalizer);
            }
            StmtKind::Throw { arg } | StmtKind::Return { arg } => self.expr(*arg),
            StmtKind::With { object, body } => {
                self.expr(*object);
                self.stmt(*body);
            }
            StmtKind::Labeled { body, .. } => self.stmt(*body),
            StmtKind::FunctionDecl { func } => self.function(*func),
            StmtKind::ClassDecl { class } => self.class(*class),
            StmtKind::Empty
            | StmtKind::Break { .. }
            | StmtKind::Continue { .. }
            | StmtKind::Debugger => {}
        }
    }

    fn head(&mut self, head: &ForHead) {
        match head {
            ForHead::Var(_, decls) => {
                for d in self.arena.declarators(*decls) {
                    self.pat(d.pat);
                }
            }
            ForHead::Expr(e) => self.expr(*e),
        }
    }

    fn pat(&mut self, id: PatId) {
        if self.found || id.is_none() {
            return;
        }
        if matches!(self.arena.pat(id).kind, PatKind::Ident(_)) {
            let node = self.arena.pat(id);
            if let PatKind::Ident(atom) = node.kind {
                self.hit(atom, node.span);
            }
            return;
        }
        let node = self.arena.pat(id);
        match &node.kind {
            PatKind::Ident(_) => {}
            PatKind::Array { elems } => {
                for &p in self.arena.pat_items(*elems) {
                    self.pat(p);
                }
            }
            PatKind::Object { props } => {
                for prop in self.arena.pat_props(*props) {
                    match prop {
                        PatProp::KeyValue { key, value } => {
                            self.prop_key(key);
                            self.pat(*value);
                        }
                        PatProp::Shorthand { name, init } => {
                            self.hit(*name, node.span);
                            self.expr(*init);
                        }
                        PatProp::Rest(rest) => self.pat(*rest),
                    }
                }
            }
            PatKind::Default { pat, init } => {
                self.pat(*pat);
                self.expr(*init);
            }
            PatKind::Rest(inner) => self.pat(*inner),
        }
    }

    fn prop_key(&mut self, key: &PropKey) {
        match key {
            PropKey::Computed(e) => self.expr(*e),
            PropKey::Ident(atom) => {
                if let Some(expr) = self.arena.exprs.first() {
                    let _ = expr;
                }
                let _ = atom;
            }
            _ => {}
        }
    }

    fn function(&mut self, id: FnId) {
        let node = &self.arena.functions[id.0 as usize];
        for &p in self.arena.pat_items(node.params) {
            self.pat(p);
        }
        for &s in self.arena.stmt_items(node.body) {
            self.stmt(s);
        }
        self.expr(node.expr_body);
    }

    fn class(&mut self, id: ClassId) {
        let node = &self.arena.classes[id.0 as usize];
        self.expr(node.heritage);
        for elem in self.arena.class_elems(node.elems) {
            match elem {
                ClassElementAst::Method { key, func, .. } => {
                    self.prop_key(key);
                    self.function(*func);
                }
                ClassElementAst::Field { key, value, .. } => {
                    self.prop_key(key);
                    self.expr(*value);
                }
                ClassElementAst::StaticBlock { body, .. } => {
                    for &s in self.arena.stmt_items(*body) {
                        self.stmt(s);
                    }
                }
            }
        }
    }

    fn expr(&mut self, id: ExprId) {
        if self.found || id.is_none() {
            return;
        }
        let node = self.arena.expr(id);
        match &node.kind {
            ExprKind::Identifier(atom) => {
                self.hit(*atom, node.span);
            }
            ExprKind::Array { elems } => {
                for elem in self.arena.array_elems(*elems) {
                    if let ArrayElem::Expr(e) = elem {
                        self.expr(*e);
                    }
                }
            }
            ExprKind::Object { props } => {
                for prop_id in self.arena.prop_items(*props) {
                    match &self.arena.props[prop_id.0 as usize] {
                        PropAst::Init { key, value, .. } => {
                            self.prop_key(key);
                            self.expr(*value);
                        }
                        PropAst::Method { key, func, .. } => {
                            self.prop_key(key);
                            self.function(*func);
                        }
                        PropAst::Spread { arg } => self.expr(*arg),
                        PropAst::CoverInitialized { init, .. } => self.expr(*init),
                    }
                }
            }
            ExprKind::Template { parts } => self.template(*parts),
            ExprKind::TaggedTemplate { tag, parts } => {
                self.expr(*tag);
                self.template(*parts);
            }
            ExprKind::Function(func) | ExprKind::Arrow(func) => self.function(*func),
            ExprKind::Class(class) => self.class(*class),
            ExprKind::Unary { arg, .. } | ExprKind::Update { arg, .. } => self.expr(*arg),
            ExprKind::Binary { left, right, .. } | ExprKind::Logical { left, right, .. } => {
                self.expr(*left);
                self.expr(*right);
            }
            ExprKind::Assign { target, value, .. } => {
                self.expr(*target);
                self.expr(*value);
            }
            ExprKind::Conditional {
                test,
                consequent,
                alternate,
            } => {
                self.expr(*test);
                self.expr(*consequent);
                self.expr(*alternate);
            }
            ExprKind::Sequence { items } => {
                for &e in self.arena.expr_items(*items) {
                    self.expr(e);
                }
            }
            ExprKind::Member {
                object, property, ..
            } => {
                self.expr(*object);
                if let MemberProp::Expr(e) = property {
                    self.expr(*e);
                }
            }
            ExprKind::Call { callee, args, .. } => {
                self.expr(*callee);
                for &a in self.arena.expr_items(*args) {
                    self.expr(a);
                }
            }
            ExprKind::New { callee, args } => {
                self.expr(*callee);
                for &a in self.arena.expr_items(*args) {
                    self.expr(a);
                }
            }
            ExprKind::Spread { arg } | ExprKind::Yield { arg, .. } => self.expr(*arg),
            ExprKind::Await { arg } => self.expr(*arg),
            ExprKind::ImportCall { args } => {
                for &a in self.arena.expr_items(*args) {
                    self.expr(a);
                }
            }
            ExprKind::Paren { inner } => self.expr(*inner),
            _ => {}
        }
    }

    fn template(&mut self, range: Range) {
        for part in self.arena.template_parts(range) {
            if let TemplatePart::Expr(e) = part {
                self.expr(*e);
            }
        }
    }
}

/// Returns `true` when `atom` appears anywhere in the statement list.
pub(crate) fn mentions_atom(arena: &AstArena, stmts: &[StmtId], atom: Atom) -> bool {
    first_ref_before(arena, stmts, atom, u32::MAX)
}

/// Returns `true` when `atom` appears in an expression tree.
pub(crate) fn expr_mentions(arena: &AstArena, expr: ExprId, atom: Atom) -> bool {
    if expr.is_none() {
        return false;
    }
    let mut finder = RefFinder {
        arena,
        atom,
        limit: u32::MAX,
        found: false,
    };
    finder.expr(expr);
    finder.found
}

/// Detects syntactic `with` or direct `eval(...)` in one function body.
pub(crate) fn body_has_dynamic_env(arena: &AstArena, stmts: &[StmtId], eval_atom: Atom) -> bool {
    let mut scan = DynamicScan {
        arena,
        eval_atom,
        found: false,
    };
    for &stmt in stmts {
        scan.stmt(stmt);
        if scan.found {
            return true;
        }
    }
    false
}

struct DynamicScan<'a> {
    arena: &'a AstArena,
    eval_atom: Atom,
    found: bool,
}

impl DynamicScan<'_> {
    fn stmt(&mut self, id: StmtId) {
        if self.found || id.is_none() {
            return;
        }
        let node = self.arena.stmt(id);
        match &node.kind {
            StmtKind::With { object, body } => {
                self.found = true;
                self.expr(*object);
                let _ = body;
            }
            StmtKind::Block { body } => {
                for &s in self.arena.stmt_items(*body) {
                    self.stmt(s);
                }
            }
            StmtKind::Expr { expr } | StmtKind::Throw { arg: expr } => self.expr(*expr),
            StmtKind::Return { arg } => self.expr(*arg),
            StmtKind::VarDecl { decls, .. } => {
                for d in self.arena.declarators(*decls) {
                    self.expr(d.init);
                }
            }
            StmtKind::If {
                test,
                consequent,
                alternate,
            } => {
                self.expr(*test);
                self.stmt(*consequent);
                self.stmt(*alternate);
            }
            StmtKind::For {
                init,
                test,
                update,
                body,
            } => {
                match init {
                    ForInit::Expr(e) => self.expr(*e),
                    ForInit::Var(_, decls) => {
                        for d in self.arena.declarators(*decls) {
                            self.expr(d.init);
                        }
                    }
                    ForInit::None => {}
                }
                self.expr(*test);
                self.expr(*update);
                self.stmt(*body);
            }
            StmtKind::ForIn { right, body, .. } | StmtKind::ForOf { right, body, .. } => {
                self.expr(*right);
                self.stmt(*body);
            }
            StmtKind::While { test, body } => {
                self.expr(*test);
                self.stmt(*body);
            }
            StmtKind::DoWhile { body, test } => {
                self.stmt(*body);
                self.expr(*test);
            }
            StmtKind::Switch {
                discriminant,
                cases,
            } => {
                self.expr(*discriminant);
                for case in self.arena.cases(*cases) {
                    self.expr(case.test);
                    for &s in self.arena.stmt_items(case.consequent) {
                        self.stmt(s);
                    }
                }
            }
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => {
                self.stmt(*block);
                if let Some(clause) = handler {
                    self.stmt(clause.body);
                }
                self.stmt(*finalizer);
            }
            StmtKind::Labeled { body, .. } => self.stmt(*body),
            _ => {}
        }
    }

    fn expr(&mut self, id: ExprId) {
        if self.found || id.is_none() {
            return;
        }
        let node = self.arena.expr(id);
        match &node.kind {
            ExprKind::Call { callee, args, .. } => {
                if let ExprKind::Identifier(atom) = self.arena.expr(*callee).kind
                    && atom == self.eval_atom
                {
                    self.found = true;
                    return;
                }
                self.expr(*callee);
                for &a in self.arena.expr_items(*args) {
                    self.expr(a);
                }
            }
            ExprKind::Array { elems } => {
                for elem in self.arena.array_elems(*elems) {
                    if let ArrayElem::Expr(e) = elem {
                        self.expr(*e);
                    }
                }
            }
            ExprKind::Object { props } => {
                for prop_id in self.arena.prop_items(*props) {
                    if let PropAst::Init { value, .. }
                    | PropAst::Spread { arg: value }
                    | PropAst::CoverInitialized { init: value, .. } =
                        &self.arena.props[prop_id.0 as usize]
                    {
                        self.expr(*value);
                    }
                }
            }
            ExprKind::Unary { arg, .. } | ExprKind::Update { arg, .. } => self.expr(*arg),
            ExprKind::Binary { left, right, .. } | ExprKind::Logical { left, right, .. } => {
                self.expr(*left);
                self.expr(*right);
            }
            ExprKind::Assign { target, value, .. } => {
                self.expr(*target);
                self.expr(*value);
            }
            ExprKind::Conditional {
                test,
                consequent,
                alternate,
            } => {
                self.expr(*test);
                self.expr(*consequent);
                self.expr(*alternate);
            }
            ExprKind::Sequence { items } => {
                for &e in self.arena.expr_items(*items) {
                    self.expr(e);
                }
            }
            ExprKind::Member {
                object, property, ..
            } => {
                self.expr(*object);
                if let MemberProp::Expr(e) = property {
                    self.expr(*e);
                }
            }
            ExprKind::New { callee, args } => {
                self.expr(*callee);
                for &a in self.arena.expr_items(*args) {
                    self.expr(a);
                }
            }
            ExprKind::Spread { arg } | ExprKind::Yield { arg, .. } | ExprKind::Await { arg } => {
                self.expr(*arg);
            }
            ExprKind::Paren { inner } => self.expr(*inner),
            _ => {}
        }
    }
}

impl<'a> crate::compiler::emit::Compiler<'a> {
    fn find_in_func_scopes(&self, func_idx: usize, atom: Atom) -> Option<Binding> {
        let ctx = self.funcs.get(func_idx)?;
        for frame in ctx.scopes.iter().rev() {
            if let Some(binding) = frame.find(atom) {
                return Some(binding);
            }
        }
        None
    }

    fn mark_captured(&mut self, owner: usize, id: u32) {
        if let Some(ctx) = self.funcs.get_mut(owner) {
            for frame in ctx.scopes.iter_mut().rev() {
                if let Some(binding) = frame.bindings.iter_mut().find(|b| b.id == id) {
                    binding.captured = true;
                    return;
                }
            }
        }
    }

    fn ensure_upvalue(
        &mut self,
        func_idx: usize,
        owner: usize,
        binding_id: u32,
        reg: u8,
    ) -> Result<u16, JsError> {
        if let Some(ctx) = self.funcs.get(func_idx)
            && let Some(&(_, idx)) = ctx.upvalue_cache.iter().find(|(id, _)| *id == binding_id)
        {
            return Ok(idx);
        }
        let parent = self
            .funcs
            .get(func_idx)
            .and_then(|ctx| ctx.parent)
            .ok_or_else(|| {
                JsError::new(ErrorKind::InternalError, "upvalue capture without parent")
            })?;
        let desc = if parent == owner {
            self.mark_captured(owner, binding_id);
            UpvalueDesc {
                is_local: true,
                index: reg as u16,
            }
        } else {
            let parent_slot = self.ensure_upvalue(parent, owner, binding_id, reg)?;
            UpvalueDesc {
                is_local: false,
                index: parent_slot,
            }
        };
        let ctx = self.funcs.get_mut(func_idx).ok_or_else(|| {
            JsError::new(
                ErrorKind::InternalError,
                "missing compiler frame for capture",
            )
        })?;
        if ctx.upvalues.len() >= u16::MAX as usize {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "upvalue table overflow",
            ));
        }
        let idx = ctx.upvalues.len() as u16;
        ctx.upvalues.push(desc);
        ctx.upvalue_cache.push((binding_id, idx));
        Ok(idx)
    }

    /// Resolves an identifier against current and enclosing lexical scopes.
    pub(crate) fn resolve_name(&mut self, atom: Atom) -> Result<Resolved, JsError> {
        let cur = self.cur;
        if let Some(binding) = self.find_in_func_scopes(cur, atom) {
            return self.resolved_from_binding(cur, binding);
        }
        let mut parent = self.funcs.get(cur).and_then(|ctx| ctx.parent);
        while let Some(owner) = parent {
            if let Some(binding) = self.find_in_func_scopes(owner, atom) {
                if binding.global {
                    return Ok(Resolved::Global);
                }
                let index = self.ensure_upvalue(cur, binding.owner, binding.id, binding.reg)?;
                return Ok(Resolved::Upval {
                    index,
                    kind: binding.kind,
                    init_pos: binding.init_pos,
                    needs_tdz: binding.needs_tdz,
                });
            }
            parent = self.funcs.get(owner).and_then(|ctx| ctx.parent);
        }
        Ok(Resolved::Global)
    }

    fn resolved_from_binding(&self, cur: usize, binding: Binding) -> Result<Resolved, JsError> {
        if binding.global {
            return Ok(Resolved::Global);
        }
        if binding.owner != cur {
            let index = binding.id;
            let _ = index;
            return Err(JsError::new(
                ErrorKind::InternalError,
                "local binding from foreign frame",
            ));
        }
        Ok(Resolved::Local {
            reg: binding.reg,
            kind: binding.kind,
            init_pos: binding.init_pos,
            needs_tdz: binding.needs_tdz,
        })
    }

    /// Looks up a binding in the function root scope (for Annex B outer writes).
    pub(crate) fn lookup_func_root(&self, atom: Atom) -> Option<Binding> {
        let ctx = self.funcs.get(self.cur)?;
        ctx.scopes
            .get(ctx.func_scope)?
            .bindings
            .iter()
            .find(|b| b.atom == atom)
            .copied()
    }

    /// Returns true when the current function has any captured binding in scope.
    pub(crate) fn scope_has_captured(&self, scope_idx: usize) -> bool {
        self.funcs
            .get(self.cur)
            .and_then(|ctx| ctx.scopes.get(scope_idx))
            .is_some_and(|frame| frame.bindings.iter().any(|b| b.captured))
    }

    /// Returns the start register of a scope frame.
    pub(crate) fn scope_start_reg(&self, scope_idx: usize) -> u8 {
        self.funcs
            .get(self.cur)
            .and_then(|ctx| ctx.scopes.get(scope_idx))
            .map_or(0, |frame| frame.start_reg)
    }

    /// Returns the current active binding for `atom` if local to this frame.
    pub(crate) fn local_binding(&self, atom: Atom) -> Option<Binding> {
        self.find_in_func_scopes(self.cur, atom)
    }
}
