// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Reference names that a deferred function resolves outside its own scopes.

use rustc_hash::FxHashSet;

use crate::atom::{Atom, AtomTable};
use crate::compiler::scope::{NameList, collect_block_lexicals, collect_function_vars, pattern_names};
use crate::parser::ast::visit::{AstVisitor, walk_expr, walk_prop, walk_stmt, walk_stmts};
use crate::parser::ast::*;

/// Compiler-owned atoms for `this`, `arguments`, and `new.target`.
#[derive(Clone, Copy)]
pub(crate) struct SpecialAtoms {
    pub this: Atom,
    pub arguments: Atom,
    pub new_target: Atom,
}

pub(crate) fn free_reference_atoms(
    arena: &AstArena,
    atoms: &AtomTable,
    func: &FunctionAst,
    special: SpecialAtoms,
) -> FxHashSet<Atom> {
    let mut scanner = FreeScanner {
        arena,
        atoms,
        special,
        scopes: Vec::new(),
        free: FxHashSet::default(),
    };
    scanner.function_body(func);
    scanner.free
}

struct FreeScanner<'a> {
    arena: &'a AstArena,
    atoms: &'a AtomTable,
    special: SpecialAtoms,
    scopes: Vec<FxHashSet<Atom>>,
    free: FxHashSet<Atom>,
}

impl FreeScanner<'_> {
    fn is_bound(&self, atom: Atom) -> bool {
        self.scopes.iter().rev().any(|scope| scope.contains(&atom))
    }

    fn note(&mut self, atom: Atom) {
        if !atom.is_invalid() && !self.is_bound(atom) {
            self.free.insert(atom);
        }
    }

    fn push_scope(&mut self, names: FxHashSet<Atom>) {
        self.scopes.push(names);
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    fn function_body(&mut self, func: &FunctionAst) {
        let arena = self.arena;
        let mut param_scope = FxHashSet::default();
        for &pat in arena.pat_items(func.params) {
            let mut names = NameList::new();
            pattern_names(arena, pat, &mut names);
            for (atom, _) in names {
                param_scope.insert(atom);
            }
        }
        if !func.is_arrow {
            param_scope.insert(self.special.this);
            param_scope.insert(self.special.arguments);
            param_scope.insert(self.special.new_target);
        }
        self.push_scope(param_scope);
        for &pat in arena.pat_items(func.params) {
            self.visit_pat(arena, pat);
        }
        let stmts = arena.stmt_items(func.body);
        let mut body_scope = FxHashSet::default();
        for (atom, _) in collect_function_vars(arena, stmts, !func.strict) {
            body_scope.insert(atom);
        }
        for decl in collect_block_lexicals(arena, stmts) {
            body_scope.insert(decl.atom);
        }
        if !func.is_arrow {
            body_scope.insert(self.special.this);
            body_scope.insert(self.special.arguments);
            body_scope.insert(self.special.new_target);
        }
        self.push_scope(body_scope);
        if !func.expr_body.is_none() {
            self.visit_expr(arena, func.expr_body);
        } else {
            walk_stmts(self, arena, func.body);
        }
        self.pop_scope();
        self.pop_scope();
    }
}

impl AstVisitor for FreeScanner<'_> {
    fn visit_stmt(&mut self, arena: &AstArena, id: StmtId) {
        if id.is_none() {
            return;
        }
        match &arena.stmt(id).kind {
            StmtKind::Block { body } => {
                let mut scope = FxHashSet::default();
                for decl in collect_block_lexicals(arena, arena.stmt_items(*body)) {
                    scope.insert(decl.atom);
                }
                self.push_scope(scope);
                walk_stmt(self, arena, id);
                self.pop_scope();
            }
            StmtKind::For { init, .. } => {
                let mut loop_scope = FxHashSet::default();
                if let ForInit::Var(kind, decls) = init
                    && *kind != VarKind::Var
                {
                    for decl in arena.declarators(*decls) {
                        let mut names = NameList::new();
                        pattern_names(arena, decl.pat, &mut names);
                        for (atom, _) in names {
                            loop_scope.insert(atom);
                        }
                    }
                }
                let pushed = !loop_scope.is_empty();
                if pushed {
                    self.push_scope(loop_scope);
                }
                walk_stmt(self, arena, id);
                if pushed {
                    self.pop_scope();
                }
            }
            StmtKind::ForIn { left, right, body }
            | StmtKind::ForOf {
                left, right, body, ..
            } => {
                let mut loop_scope = FxHashSet::default();
                if let ForHead::Var(kind, decls) = left
                    && *kind != VarKind::Var
                {
                    for decl in arena.declarators(*decls) {
                        let mut names = NameList::new();
                        pattern_names(arena, decl.pat, &mut names);
                        for (atom, _) in names {
                            loop_scope.insert(atom);
                        }
                    }
                }
                let pushed = !loop_scope.is_empty();
                if pushed {
                    self.push_scope(loop_scope);
                }
                match left {
                    ForHead::Expr(expr) => self.visit_expr(arena, *expr),
                    ForHead::Var(_, decls) => {
                        for decl in arena.declarators(*decls) {
                            self.visit_pat(arena, decl.pat);
                        }
                    }
                }
                self.visit_expr(arena, *right);
                self.visit_stmt(arena, *body);
                if pushed {
                    self.pop_scope();
                }
            }
            StmtKind::Switch {
                discriminant,
                cases,
            } => {
                let (discriminant, cases) = (*discriminant, *cases);
                self.visit_expr(arena, discriminant);
                let mut scope = FxHashSet::default();
                for case in arena.cases(cases) {
                    for decl in collect_block_lexicals(arena, arena.stmt_items(case.consequent)) {
                        scope.insert(decl.atom);
                    }
                }
                self.push_scope(scope);
                for case in arena.cases(cases) {
                    self.visit_expr(arena, case.test);
                    walk_stmts(self, arena, case.consequent);
                }
                self.pop_scope();
            }
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => {
                let (block, finalizer) = (*block, *finalizer);
                self.visit_stmt(arena, block);
                if let Some(clause) = handler {
                    let mut scope = FxHashSet::default();
                    let mut names = NameList::new();
                    pattern_names(arena, clause.param, &mut names);
                    for (atom, _) in names {
                        scope.insert(atom);
                    }
                    let pushed = !scope.is_empty();
                    if pushed {
                        self.push_scope(scope);
                    }
                    self.visit_pat(arena, clause.param);
                    self.visit_stmt(arena, clause.body);
                    if pushed {
                        self.pop_scope();
                    }
                }
                self.visit_stmt(arena, finalizer);
            }
            _ => walk_stmt(self, arena, id),
        }
    }

    fn visit_expr(&mut self, arena: &AstArena, id: ExprId) {
        // Sums and chains of calls are nested to the left, as deeply as they are long. The parser
        // accepts any length because it does not recurse there either.
        let mut current = id;
        let node = loop {
            if current.is_none() {
                return;
            }
            let node = arena.expr(current);
            let next = match &node.kind {
                ExprKind::Binary { left, right, .. } | ExprKind::Logical { left, right, .. } => {
                    self.visit_expr(arena, *right);
                    *left
                }
                ExprKind::Member {
                    object, property, ..
                } => {
                    if let MemberProp::Expr(expr) = property {
                        self.visit_expr(arena, *expr);
                    }
                    *object
                }
                ExprKind::Call { callee, args, .. } => {
                    for &arg in arena.expr_items(*args) {
                        self.visit_expr(arena, arg);
                    }
                    if matches!(arena.expr(*callee).kind, ExprKind::Super) {
                        self.note(self.special.new_target);
                    }
                    *callee
                }
                _ => break node,
            };
            current = next;
        };
        match &node.kind {
            ExprKind::This | ExprKind::Super => self.note(self.special.this),
            ExprKind::Identifier(atom) => self.note(*atom),
            ExprKind::MetaProperty { meta, property } => {
                if self.atoms.resolve(*meta) == Some("new")
                    && self.atoms.resolve(*property) == Some("target")
                {
                    self.note(self.special.new_target);
                }
            }
            ExprKind::Object { props } => {
                for prop_id in arena.prop_items(*props) {
                    match &arena.props[prop_id.0 as usize] {
                        PropAst::CoverInitialized { name, init } => {
                            self.note(*name);
                            self.visit_expr(arena, *init);
                        }
                        prop => walk_prop(self, arena, prop),
                    }
                }
            }
            _ => walk_expr(self, arena, current),
        }
    }

    fn visit_function(&mut self, arena: &AstArena, id: FnId) {
        let func = &arena.functions[id.0 as usize];
        let own_name = func.name;
        let pushed = own_name.is_some();
        if let Some(name) = own_name {
            let mut scope = FxHashSet::default();
            scope.insert(name);
            self.push_scope(scope);
        }
        self.function_body(func);
        if pushed {
            self.pop_scope();
        }
    }

    fn visit_class(&mut self, arena: &AstArena, id: ClassId) {
        let class = &arena.classes[id.0 as usize];
        let class_name = class.name;
        let heritage = class.heritage;
        let elems = class.elems;
        let pushed = class_name.is_some();
        if let Some(name) = class_name {
            let mut scope = FxHashSet::default();
            scope.insert(name);
            self.push_scope(scope);
        }
        self.visit_expr(arena, heritage);
        for elem in arena.class_elems(elems) {
            match elem {
                ClassElementAst::Method { key, func, .. } => {
                    self.visit_prop_key(arena, key);
                    self.visit_function(arena, *func);
                }
                ClassElementAst::Field { key, value, .. } => {
                    self.visit_prop_key(arena, key);
                    let mut scope = FxHashSet::default();
                    scope.insert(self.special.this);
                    scope.insert(self.special.new_target);
                    self.push_scope(scope);
                    self.visit_expr(arena, *value);
                    self.pop_scope();
                }
                ClassElementAst::StaticBlock { body, .. } => {
                    let stmts = arena.stmt_items(*body);
                    let mut scope = FxHashSet::default();
                    scope.insert(self.special.this);
                    scope.insert(self.special.new_target);
                    for (atom, _) in collect_function_vars(arena, stmts, false) {
                        scope.insert(atom);
                    }
                    for decl in collect_block_lexicals(arena, stmts) {
                        scope.insert(decl.atom);
                    }
                    self.push_scope(scope);
                    walk_stmts(self, arena, *body);
                    self.pop_scope();
                }
            }
        }
        if pushed {
            self.pop_scope();
        }
    }
}
