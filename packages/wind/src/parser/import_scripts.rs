// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Literal `importScripts(...)` URL extraction matching the Core contract.

use super::ast::{
    ArrayElem, ClassElementAst, ExprId, ExprKind, ForHead, ForInit, FunctionAst, MemberProp, PatId,
    PatKind, PatProp, PropAst, PropKey, Range, StmtId, StmtKind, TemplatePart,
};
use super::parse_script;
use crate::atom::{Atom, AtomTable};

const MAX_WALK_DEPTH: u32 = 1024;

/// The string-literal arguments of each `importScripts(...)` or `<object>.importScripts(...)`
/// call, in source order, up to the first argument of any other kind. A script that does not
/// parse, or nests deeper than the stack budget allows, gives none.
pub fn import_scripts_literals(source: &str) -> Vec<String> {
    let f: fn(&str) -> Vec<String> = find_import_scripts_literals;
    std::hint::black_box(f)(source)
}

#[inline(never)]
fn find_import_scripts_literals(source: &str) -> Vec<String> {
    let mut atoms = AtomTable::new();
    let Ok(program) = parse_script(source, &mut atoms, false) else {
        return Vec::new();
    };
    if program.body.is_empty() {
        return Vec::new();
    }
    let target = atoms.intern("importScripts");
    let mut finder = Finder {
        arena: &program.arena,
        target,
        urls: Vec::new(),
        aborted: false,
    };
    finder.visit_stmts(program.body, 0);
    if finder.aborted {
        return Vec::new();
    }
    finder.urls
}

struct Finder<'a> {
    arena: &'a super::ast::AstArena,
    target: Atom,
    urls: Vec<String>,
    aborted: bool,
}

impl Finder<'_> {
    fn visit_stmts(&mut self, range: Range, depth: u32) {
        if !self.check_depth(depth) {
            return;
        }
        for &stmt in self.arena.stmt_items(range) {
            self.visit_stmt(stmt, depth + 1);
            if self.aborted {
                return;
            }
        }
    }

    fn check_depth(&mut self, depth: u32) -> bool {
        if self.aborted {
            return false;
        }
        if depth > MAX_WALK_DEPTH {
            self.aborted = true;
            return false;
        }
        true
    }

    fn visit_stmt(&mut self, id: StmtId, depth: u32) {
        if !self.check_depth(depth) {
            return;
        }
        let stmt = self.arena.stmt(id);
        match &stmt.kind {
            StmtKind::Block { body } => self.visit_stmts(*body, depth + 1),
            StmtKind::Expr { expr } => self.visit_expr(*expr, depth + 1),
            StmtKind::VarDecl { decls, .. } => self.visit_declarators(*decls, depth + 1),
            StmtKind::If {
                test,
                consequent,
                alternate,
            } => {
                self.visit_expr(*test, depth + 1);
                self.visit_stmt(*consequent, depth + 1);
                if !alternate.is_none() {
                    self.visit_stmt(*alternate, depth + 1);
                }
            }
            StmtKind::For {
                init,
                test,
                update,
                body,
            } => {
                self.visit_for_init(init, depth + 1);
                if !test.is_none() {
                    self.visit_expr(*test, depth + 1);
                }
                if !update.is_none() {
                    self.visit_expr(*update, depth + 1);
                }
                self.visit_stmt(*body, depth + 1);
            }
            StmtKind::ForIn { left, right, body }
            | StmtKind::ForOf {
                left, right, body, ..
            } => {
                self.visit_for_head(left, depth + 1);
                self.visit_expr(*right, depth + 1);
                self.visit_stmt(*body, depth + 1);
            }
            StmtKind::While { test, body } => {
                self.visit_expr(*test, depth + 1);
                self.visit_stmt(*body, depth + 1);
            }
            StmtKind::DoWhile { body, test } => {
                self.visit_stmt(*body, depth + 1);
                self.visit_expr(*test, depth + 1);
            }
            StmtKind::Switch {
                discriminant,
                cases,
            } => {
                self.visit_expr(*discriminant, depth + 1);
                for case in self.arena.cases(*cases) {
                    if !case.test.is_none() {
                        self.visit_expr(case.test, depth + 1);
                    }
                    self.visit_stmts(case.consequent, depth + 1);
                }
            }
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => {
                self.visit_stmt(*block, depth + 1);
                if let Some(clause) = handler {
                    if !clause.param.is_none() {
                        self.visit_pat(clause.param, depth + 1);
                    }
                    self.visit_stmt(clause.body, depth + 1);
                }
                if !finalizer.is_none() {
                    self.visit_stmt(*finalizer, depth + 1);
                }
            }
            StmtKind::Throw { arg } | StmtKind::Return { arg } if !arg.is_none() => {
                self.visit_expr(*arg, depth + 1);
            }
            StmtKind::Throw { .. } | StmtKind::Return { .. } => {}
            StmtKind::With { object, body } => {
                self.visit_expr(*object, depth + 1);
                self.visit_stmt(*body, depth + 1);
            }
            StmtKind::Labeled { body, .. } => self.visit_stmt(*body, depth + 1),
            StmtKind::FunctionDecl { func } => self.visit_function(*func, depth + 1),
            StmtKind::ClassDecl { class } => self.visit_class(*class, depth + 1),
            StmtKind::Empty
            | StmtKind::Break { .. }
            | StmtKind::Continue { .. }
            | StmtKind::Debugger => {}
        }
    }

    fn visit_for_init(&mut self, init: &ForInit, depth: u32) {
        match init {
            ForInit::None => {}
            ForInit::Expr(expr) => self.visit_expr(*expr, depth),
            ForInit::Var(_, decls) => self.visit_declarators(*decls, depth),
        }
    }

    fn visit_for_head(&mut self, head: &ForHead, depth: u32) {
        match head {
            ForHead::Var(_, decls) => self.visit_declarators(*decls, depth),
            ForHead::Expr(expr) => self.visit_expr(*expr, depth),
        }
    }

    fn visit_declarators(&mut self, decls: Range, depth: u32) {
        if !self.check_depth(depth) {
            return;
        }
        for decl in self.arena.declarators(decls) {
            self.visit_pat(decl.pat, depth + 1);
            if !decl.init.is_none() {
                self.visit_expr(decl.init, depth + 1);
            }
        }
    }

    fn visit_pat(&mut self, id: PatId, depth: u32) {
        if id.is_none() || !self.check_depth(depth) {
            return;
        }
        let pat = self.arena.pat(id);
        match &pat.kind {
            PatKind::Ident(_) => {}
            PatKind::Array { elems } => {
                for &elem in self.arena.pat_items(*elems) {
                    self.visit_pat(elem, depth + 1);
                }
            }
            PatKind::Object { props } => {
                for prop in self.arena.pat_props(*props) {
                    match prop {
                        PatProp::KeyValue { key, value } => {
                            self.visit_prop_key(*key, depth + 1);
                            self.visit_pat(*value, depth + 1);
                        }
                        PatProp::Shorthand { init, .. } => {
                            if !init.is_none() {
                                self.visit_expr(*init, depth + 1);
                            }
                        }
                        PatProp::Rest(inner) => self.visit_pat(*inner, depth + 1),
                    }
                }
            }
            PatKind::Default { pat: inner, init } => {
                self.visit_pat(*inner, depth + 1);
                self.visit_expr(*init, depth + 1);
            }
            PatKind::Rest(inner) => self.visit_pat(*inner, depth + 1),
        }
    }

    fn visit_prop_key(&mut self, key: PropKey, depth: u32) {
        if let PropKey::Computed(expr) = key {
            self.visit_expr(expr, depth);
        }
    }

    fn visit_function(&mut self, id: super::ast::FnId, depth: u32) {
        if !self.check_depth(depth) {
            return;
        }
        let func: &FunctionAst = &self.arena.functions[id.0 as usize];
        for &param in self.arena.pat_items(func.params) {
            self.visit_pat(param, depth + 1);
        }
        if !func.expr_body.is_none() {
            self.visit_expr(func.expr_body, depth + 1);
        } else {
            self.visit_stmts(func.body, depth + 1);
        }
    }

    fn visit_class(&mut self, id: super::ast::ClassId, depth: u32) {
        if !self.check_depth(depth) {
            return;
        }
        let class = &self.arena.classes[id.0 as usize];
        if !class.heritage.is_none() {
            self.visit_expr(class.heritage, depth + 1);
        }
        for elem in self.arena.class_elems(class.elems) {
            match elem {
                ClassElementAst::Method { key, func, .. } => {
                    self.visit_prop_key(*key, depth + 1);
                    self.visit_function(*func, depth + 1);
                }
                ClassElementAst::Field { key, value, .. } => {
                    self.visit_prop_key(*key, depth + 1);
                    if !value.is_none() {
                        self.visit_expr(*value, depth + 1);
                    }
                }
                ClassElementAst::StaticBlock { body, .. } => {
                    self.visit_stmts(*body, depth + 1);
                }
            }
        }
    }

    fn visit_expr(&mut self, id: ExprId, depth: u32) {
        if id.is_none() || !self.check_depth(depth) {
            return;
        }
        let node = self.arena.expr(id);
        match &node.kind {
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
            | ExprKind::MetaProperty { .. } => {}
            ExprKind::Array { elems } => {
                for elem in self.arena.array_elems(*elems) {
                    if let ArrayElem::Expr(item) = elem {
                        self.visit_expr(*item, depth + 1);
                    }
                }
            }
            ExprKind::Object { props } => self.visit_object_props(*props, depth + 1),
            ExprKind::Template { parts } => self.visit_template_parts(*parts, depth + 1),
            ExprKind::TaggedTemplate { tag, parts } => {
                self.visit_expr(*tag, depth + 1);
                self.visit_template_parts(*parts, depth + 1);
            }
            ExprKind::Function(func) | ExprKind::Arrow(func) => {
                self.visit_function(*func, depth + 1);
            }
            ExprKind::Class(class) => self.visit_class(*class, depth + 1),
            ExprKind::Unary { arg, .. }
            | ExprKind::Update { arg, .. }
            | ExprKind::Await { arg }
            | ExprKind::Spread { arg } => self.visit_expr(*arg, depth + 1),
            ExprKind::Yield { arg, .. } => {
                if !arg.is_none() {
                    self.visit_expr(*arg, depth + 1);
                }
            }
            ExprKind::Binary { left, right, .. } | ExprKind::Logical { left, right, .. } => {
                self.visit_expr(*left, depth + 1);
                self.visit_expr(*right, depth + 1);
            }
            ExprKind::Assign { target, value, .. } => {
                self.visit_expr(*target, depth + 1);
                self.visit_expr(*value, depth + 1);
            }
            ExprKind::Conditional {
                test,
                consequent,
                alternate,
            } => {
                self.visit_expr(*test, depth + 1);
                self.visit_expr(*consequent, depth + 1);
                self.visit_expr(*alternate, depth + 1);
            }
            ExprKind::Sequence { items } => {
                for &item in self.arena.expr_items(*items) {
                    self.visit_expr(item, depth + 1);
                }
            }
            ExprKind::Member {
                object, property, ..
            } => {
                self.visit_expr(*object, depth + 1);
                if let MemberProp::Expr(expr) = property {
                    self.visit_expr(*expr, depth + 1);
                }
            }
            ExprKind::Call { callee, args, .. } => self.visit_call(*callee, *args, depth + 1),
            ExprKind::New { callee, args } => {
                self.visit_expr(*callee, depth + 1);
                for &arg in self.arena.expr_items(*args) {
                    self.visit_expr(arg, depth + 1);
                }
            }
            ExprKind::ImportCall { args } => {
                for &arg in self.arena.expr_items(*args) {
                    self.visit_expr(arg, depth + 1);
                }
            }
            ExprKind::Paren { inner } => self.visit_expr(*inner, depth + 1),
        }
    }

    fn visit_object_props(&mut self, props: Range, depth: u32) {
        for &prop_id in self.arena.prop_items(props) {
            let prop = &self.arena.props[prop_id.0 as usize];
            match prop {
                PropAst::Init { key, value, .. } => {
                    self.visit_prop_key(*key, depth + 1);
                    self.visit_expr(*value, depth + 1);
                }
                PropAst::Method { key, func, .. } => {
                    self.visit_prop_key(*key, depth + 1);
                    self.visit_function(*func, depth + 1);
                }
                PropAst::Spread { arg } => self.visit_expr(*arg, depth + 1),
                PropAst::CoverInitialized { init, .. } => {
                    self.visit_expr(*init, depth + 1);
                }
            }
        }
    }

    fn visit_template_parts(&mut self, parts: Range, depth: u32) {
        for part in self.arena.template_parts(parts) {
            if let TemplatePart::Expr(expr) = part {
                self.visit_expr(*expr, depth + 1);
            }
        }
    }

    fn visit_call(&mut self, callee: ExprId, args: Range, depth: u32) {
        if self.names_import_scripts(callee) {
            for &arg in self.arena.expr_items(args) {
                let Some(url) = self.literal(arg) else {
                    break;
                };
                self.urls.push(url);
            }
        }
        self.visit_expr(callee, depth + 1);
        for &arg in self.arena.expr_items(args) {
            self.visit_expr(arg, depth + 1);
        }
    }

    fn names_import_scripts(&self, callee: ExprId) -> bool {
        let node = self.arena.expr(callee);
        match &node.kind {
            ExprKind::Identifier(atom) => *atom == self.target,
            ExprKind::Member {
                object,
                property: MemberProp::Ident(atom),
                optional: false,
            } => {
                if *atom != self.target {
                    return false;
                }
                !matches!(self.arena.expr(*object).kind, ExprKind::Super)
            }
            _ => false,
        }
    }

    fn literal(&self, argument: ExprId) -> Option<String> {
        let node = self.arena.expr(argument);
        let id = match &node.kind {
            ExprKind::String(id) => *id,
            ExprKind::Template { parts } => {
                let items = self.arena.template_parts(*parts);
                if items.len() != 1 {
                    return None;
                }
                let TemplatePart::Quasi(quasi) = &items[0] else {
                    return None;
                };
                quasi.cooked?
            }
            _ => return None,
        };
        Some(self.arena.strings.to_lossy_string(id))
    }
}
