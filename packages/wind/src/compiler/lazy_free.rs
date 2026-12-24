// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Reference names that a deferred function resolves outside its own scopes.

use rustc_hash::FxHashSet;

use crate::atom::{Atom, AtomTable};
use crate::compiler::scope::{NameList, collect_block_lexicals, collect_function_vars, pattern_names};
use crate::error::JsError;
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
) -> Result<FxHashSet<Atom>, JsError> {
    let mut scanner = FreeScanner {
        arena,
        atoms,
        special,
        scopes: Vec::new(),
        free: FxHashSet::default(),
    };
    scanner.function_body(func)?;
    Ok(scanner.free)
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

    fn pattern_atoms(&self, pat: PatId) -> FxHashSet<Atom> {
        let mut out = FxHashSet::default();
        if pat.is_none() {
            return out;
        }
        let mut names = NameList::new();
        pattern_names(self.arena, pat, &mut names);
        for (atom, _) in names {
            out.insert(atom);
        }
        out
    }

    fn function_body(&mut self, func: &FunctionAst) -> Result<(), JsError> {
        let _guard = crate::nesting::guard()?;
        let mut param_scope = FxHashSet::default();
        for &pat in self.arena.pat_items(func.params) {
            let mut names = NameList::new();
            pattern_names(self.arena, pat, &mut names);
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
        for &pat in self.arena.pat_items(func.params) {
            self.binding_pat(pat)?;
        }
        let stmts = self.arena.stmt_items(func.body);
        let mut body_scope = FxHashSet::default();
        for (atom, _) in collect_function_vars(self.arena, stmts, !func.strict) {
            body_scope.insert(atom);
        }
        for decl in collect_block_lexicals(self.arena, stmts) {
            body_scope.insert(decl.atom);
        }
        if !func.is_arrow {
            body_scope.insert(self.special.this);
            body_scope.insert(self.special.arguments);
            body_scope.insert(self.special.new_target);
        }
        self.push_scope(body_scope);
        if !func.expr_body.is_none() {
            self.expr(func.expr_body)?;
        } else {
            for &stmt in stmts {
                self.stmt(stmt)?;
            }
        }
        self.pop_scope();
        self.pop_scope();
        Ok(())
    }

    fn nested_function(&mut self, id: FnId) -> Result<(), JsError> {
        let func = &self.arena.functions[id.0 as usize];
        let own_name = func.name;
        let name_scope = own_name.map(|name| {
            let mut scope = FxHashSet::default();
            scope.insert(name);
            scope
        });
        let pushed = name_scope.is_some();
        if let Some(scope) = name_scope {
            self.push_scope(scope);
        }
        self.function_body(func)?;
        if pushed {
            self.pop_scope();
        }
        Ok(())
    }

    fn binding_pat(&mut self, id: PatId) -> Result<(), JsError> {
        if id.is_none() {
            return Ok(());
        }
        let _guard = crate::nesting::guard()?;
        let arena = self.arena;
        match &arena.pat(id).kind {
            PatKind::Ident(_) => {}
            PatKind::Array { elems } => {
                for &pat in arena.pat_items(*elems) {
                    self.binding_pat(pat)?;
                }
            }
            PatKind::Object { props } => {
                for prop in arena.pat_props(*props) {
                    match prop {
                        PatProp::KeyValue { key, value } => {
                            self.prop_key(*key)?;
                            self.binding_pat(*value)?;
                        }
                        PatProp::Shorthand { init, .. } => self.expr(*init)?,
                        PatProp::Rest(rest) => self.binding_pat(*rest)?,
                    }
                }
            }
            PatKind::Default { pat, init } => {
                self.binding_pat(*pat)?;
                self.expr(*init)?;
            }
            PatKind::Rest(inner) => self.binding_pat(*inner)?,
        }
        Ok(())
    }

    fn prop_key(&mut self, key: PropKey) -> Result<(), JsError> {
        if let PropKey::Computed(expr) = key {
            self.expr(expr)?;
        }
        Ok(())
    }

    fn class(&mut self, id: ClassId) -> Result<(), JsError> {
        let _guard = crate::nesting::guard()?;
        let arena = self.arena;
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
        self.expr(heritage)?;
        for elem in arena.class_elems(elems) {
            match elem {
                ClassElementAst::Method { key, func, .. } => {
                    self.prop_key(*key)?;
                    self.nested_function(*func)?;
                }
                ClassElementAst::Field { key, value, .. } => {
                    self.prop_key(*key)?;
                    let mut scope = FxHashSet::default();
                    scope.insert(self.special.this);
                    scope.insert(self.special.new_target);
                    self.push_scope(scope);
                    self.expr(*value)?;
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
                    for &stmt in stmts {
                        self.stmt(stmt)?;
                    }
                    self.pop_scope();
                }
            }
        }
        if pushed {
            self.pop_scope();
        }
        Ok(())
    }

    fn template(&mut self, range: Range) -> Result<(), JsError> {
        let arena = self.arena;
        for part in arena.template_parts(range) {
            if let TemplatePart::Expr(expr) = part {
                self.expr(*expr)?;
            }
        }
        Ok(())
    }

    fn expr(&mut self, mut id: ExprId) -> Result<(), JsError> {
        if id.is_none() {
            return Ok(());
        }
        let _guard = crate::nesting::guard()?;
        let arena = self.arena;
        let atoms = self.atoms;
        // Sums, chains of calls and conditional tests are nested as deeply as they are long. The
        // parser accepts any length because it does not recurse there either.
        let node = loop {
            if id.is_none() {
                return Ok(());
            }
            let node = arena.expr(id);
            id = match &node.kind {
                ExprKind::Binary { left, right, .. } | ExprKind::Logical { left, right, .. } => {
                    self.expr(*right)?;
                    *left
                }
                ExprKind::Assign { target, value, .. } => {
                    self.expr(*target)?;
                    *value
                }
                ExprKind::Paren { inner } => *inner,
                ExprKind::Member {
                    object, property, ..
                } => {
                    if let MemberProp::Expr(expr) = property {
                        self.expr(*expr)?;
                    }
                    *object
                }
                ExprKind::Call { callee, args, .. } => {
                    for &arg in arena.expr_items(*args) {
                        self.expr(arg)?;
                    }
                    if matches!(arena.expr(*callee).kind, ExprKind::Super) {
                        self.note(self.special.new_target);
                    }
                    *callee
                }
                ExprKind::Conditional {
                    test,
                    consequent,
                    alternate,
                } => {
                    self.expr(*test)?;
                    self.expr(*consequent)?;
                    *alternate
                }
                _ => break node,
            };
        };
        match &node.kind {
            ExprKind::Binary { .. }
            | ExprKind::Logical { .. }
            | ExprKind::Member { .. }
            | ExprKind::Call { .. }
            | ExprKind::Conditional { .. }
            | ExprKind::Number(_)
            | ExprKind::BigInt(_)
            | ExprKind::String(_)
            | ExprKind::RegExp { .. }
            | ExprKind::Boolean(_)
            | ExprKind::Null
            | ExprKind::PrivateName(_) => {}
            ExprKind::This | ExprKind::Super => self.note(self.special.this),
            ExprKind::Identifier(atom) => self.note(*atom),
            ExprKind::Array { elems } => {
                for elem in arena.array_elems(*elems) {
                    if let ArrayElem::Expr(expr) = elem {
                        self.expr(*expr)?;
                    }
                }
            }
            ExprKind::Object { props } => {
                for prop in arena.prop_items(*props) {
                    match &arena.props[prop.0 as usize] {
                        PropAst::Init { key, value, .. } => {
                            self.prop_key(*key)?;
                            self.expr(*value)?;
                        }
                        PropAst::Method { key, func, .. } => {
                            self.prop_key(*key)?;
                            self.nested_function(*func)?;
                        }
                        PropAst::Spread { arg } => self.expr(*arg)?,
                        PropAst::CoverInitialized { name, init } => {
                            self.note(*name);
                            self.expr(*init)?;
                        }
                    }
                }
            }
            ExprKind::Template { parts } => self.template(*parts)?,
            ExprKind::TaggedTemplate { tag, parts } => {
                self.expr(*tag)?;
                self.template(*parts)?;
            }
            ExprKind::Function(func) => self.nested_function(*func)?,
            ExprKind::Arrow(func) => self.nested_function(*func)?,
            ExprKind::Class(class) => self.class(*class)?,
            ExprKind::Unary { arg, .. }
            | ExprKind::Update { arg, .. }
            | ExprKind::Await { arg }
            | ExprKind::Spread { arg } => self.expr(*arg)?,
            ExprKind::Yield { arg, .. } => self.expr(*arg)?,
            ExprKind::Assign { target, value, .. } => {
                self.expr(*target)?;
                self.expr(*value)?;
            }
            ExprKind::Sequence { items } => {
                for &item in arena.expr_items(*items) {
                    self.expr(item)?;
                }
            }
            ExprKind::New { callee, args } => {
                self.expr(*callee)?;
                for &arg in arena.expr_items(*args) {
                    self.expr(arg)?;
                }
            }
            ExprKind::ImportCall { args } => {
                for &arg in arena.expr_items(*args) {
                    self.expr(arg)?;
                }
            }
            ExprKind::MetaProperty { meta, property } => {
                if atoms.resolve(*meta) == Some("new") && atoms.resolve(*property) == Some("target")
                {
                    self.note(self.special.new_target);
                }
            }
            ExprKind::Paren { inner } => self.expr(*inner)?,
        }
        Ok(())
    }

    fn stmt(&mut self, id: StmtId) -> Result<(), JsError> {
        if id.is_none() {
            return Ok(());
        }
        let _guard = crate::nesting::guard()?;
        let arena = self.arena;
        let stmt = arena.stmt(id);
        match &stmt.kind {
            StmtKind::Block { body } => {
                let stmts = arena.stmt_items(*body);
                let mut scope = FxHashSet::default();
                for decl in collect_block_lexicals(arena, stmts) {
                    scope.insert(decl.atom);
                }
                self.push_scope(scope);
                for &expr in stmts {
                    self.stmt(expr)?;
                }
                self.pop_scope();
            }
            StmtKind::Empty | StmtKind::Break { .. } | StmtKind::Continue { .. } => {}
            StmtKind::Debugger => {}
            StmtKind::Expr { expr } => self.expr(*expr)?,
            StmtKind::VarDecl { decls, .. } => {
                for decl in arena.declarators(*decls) {
                    self.binding_pat(decl.pat)?;
                    self.expr(decl.init)?;
                }
            }
            StmtKind::If {
                test,
                consequent,
                alternate,
            } => {
                let mut test = *test;
                let mut consequent = *consequent;
                let mut alternate = *alternate;
                loop {
                    self.expr(test)?;
                    self.stmt(consequent)?;
                    if alternate.is_none() {
                        return Ok(());
                    }
                    let (next_test, next_consequent, next_alternate) =
                        match &arena.stmt(alternate).kind {
                            StmtKind::If {
                                test,
                                consequent,
                                alternate,
                            } => (*test, *consequent, *alternate),
                            _ => {
                                self.stmt(alternate)?;
                                return Ok(());
                            }
                        };
                    test = next_test;
                    consequent = next_consequent;
                    alternate = next_alternate;
                }
            }
            StmtKind::For {
                init,
                test,
                update,
                body,
            } => {
                let mut loop_scope = FxHashSet::default();
                if let ForInit::Var(kind, decls) = init
                    && *kind != VarKind::Var
                {
                    for decl in arena.declarators(*decls) {
                        for atom in self.pattern_atoms(decl.pat) {
                            loop_scope.insert(atom);
                        }
                    }
                }
                let pushed = !loop_scope.is_empty();
                if pushed {
                    self.push_scope(loop_scope);
                }
                match init {
                    ForInit::None => {}
                    ForInit::Expr(expr) => self.expr(*expr)?,
                    ForInit::Var(_, decls) => {
                        for decl in arena.declarators(*decls) {
                            self.binding_pat(decl.pat)?;
                            self.expr(decl.init)?;
                        }
                    }
                }
                self.expr(*test)?;
                self.expr(*update)?;
                self.stmt(*body)?;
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
                        for atom in self.pattern_atoms(decl.pat) {
                            loop_scope.insert(atom);
                        }
                    }
                }
                let pushed = !loop_scope.is_empty();
                if pushed {
                    self.push_scope(loop_scope);
                }
                match left {
                    ForHead::Expr(expr) => self.expr(*expr)?,
                    ForHead::Var(_, decls) => {
                        for decl in arena.declarators(*decls) {
                            self.binding_pat(decl.pat)?;
                        }
                    }
                }
                self.expr(*right)?;
                self.stmt(*body)?;
                if pushed {
                    self.pop_scope();
                }
            }
            StmtKind::While { test, body } => {
                self.expr(*test)?;
                self.stmt(*body)?;
            }
            StmtKind::DoWhile { body, test } => {
                self.stmt(*body)?;
                self.expr(*test)?;
            }
            StmtKind::Switch {
                discriminant,
                cases,
            } => {
                self.expr(*discriminant)?;
                let cases = *cases;
                let mut scope = FxHashSet::default();
                for case in arena.cases(cases) {
                    for decl in collect_block_lexicals(arena, arena.stmt_items(case.consequent)) {
                        scope.insert(decl.atom);
                    }
                }
                self.push_scope(scope);
                for case in arena.cases(cases) {
                    self.expr(case.test)?;
                    for &stmt in arena.stmt_items(case.consequent) {
                        self.stmt(stmt)?;
                    }
                }
                self.pop_scope();
            }
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => {
                self.stmt(*block)?;
                if let Some(clause) = handler {
                    let scope = self.pattern_atoms(clause.param);
                    let pushed = !scope.is_empty();
                    if pushed {
                        self.push_scope(scope);
                    }
                    self.binding_pat(clause.param)?;
                    self.stmt(clause.body)?;
                    if pushed {
                        self.pop_scope();
                    }
                }
                self.stmt(*finalizer)?;
            }
            StmtKind::Throw { arg } | StmtKind::Return { arg } => self.expr(*arg)?,
            StmtKind::With { object, body } => {
                self.expr(*object)?;
                self.stmt(*body)?;
            }
            StmtKind::Labeled { body, .. } => self.stmt(*body)?,
            StmtKind::FunctionDecl { func } => self.nested_function(*func)?,
            StmtKind::ClassDecl { class } => self.class(*class)?,
        }
        Ok(())
    }
}
