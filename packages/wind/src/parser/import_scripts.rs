// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Literal `importScripts(...)` URL extraction matching the Core contract.

use alloc::string::String;
use alloc::vec::Vec;

use super::ast::{
    AstArena, ClassId, ExprId, ExprKind, FnId, MemberProp, PatId, Range, StmtId, TemplatePart,
};
use super::parse_script;
use crate::atom::{Atom, AtomTable};
use crate::parser::ast::visit::{
    AstVisitor, walk_class, walk_expr, walk_exprs, walk_function, walk_pat, walk_stmt, walk_stmts,
};

/// The string-literal arguments of each `importScripts(...)` or `<object>.importScripts(...)`
/// call, in source order, up to the first argument of any other kind. A script that does not
/// parse, or nests deeper than the stack budget allows, gives none.
pub fn import_scripts_literals(source: &str) -> Vec<String> {
    let f: fn(&str) -> Vec<String> = find_import_scripts_literals;
    core::hint::black_box(f)(source)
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
        target,
        urls: Vec::new(),
        aborted: false,
    };
    let _nesting = crate::nesting::start();
    walk_stmts(&mut finder, &program.arena, program.body);
    if finder.aborted {
        return Vec::new();
    }
    finder.urls
}

struct Finder {
    target: Atom,
    urls: Vec<String>,
    aborted: bool,
}

impl Finder {
    fn guarded(&mut self, walk: impl FnOnce(&mut Self)) {
        if self.aborted {
            return;
        }
        match crate::nesting::guard() {
            Ok(_guard) => walk(self),
            Err(_) => self.aborted = true,
        }
    }

    fn names_import_scripts(&self, arena: &AstArena, callee: ExprId) -> bool {
        let node = arena.expr(callee);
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
                !matches!(arena.expr(*object).kind, ExprKind::Super)
            }
            _ => false,
        }
    }

    fn literal(&self, arena: &AstArena, argument: ExprId) -> Option<String> {
        let node = arena.expr(argument);
        let id = match &node.kind {
            ExprKind::String(id) => *id,
            ExprKind::Template { parts } => {
                let items = arena.template_parts(*parts);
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
        Some(arena.strings.to_lossy_string(id))
    }
}

impl AstVisitor for Finder {
    fn visit_stmt(&mut self, arena: &AstArena, id: StmtId) {
        if id.is_none() {
            return;
        }
        self.guarded(|finder| walk_stmt(finder, arena, id));
    }

    fn visit_expr(&mut self, arena: &AstArena, id: ExprId) {
        if id.is_none() {
            return;
        }
        self.guarded(|finder| walk_expr(finder, arena, id));
    }

    fn visit_call_link(&mut self, arena: &AstArena, callee: ExprId, args: Range) {
        if self.names_import_scripts(arena, callee) {
            for &arg in arena.expr_items(args) {
                let Some(url) = self.literal(arena, arg) else {
                    break;
                };
                self.urls.push(url);
            }
        }
        walk_exprs(self, arena, args);
    }

    fn visit_pat(&mut self, arena: &AstArena, id: PatId) {
        if id.is_none() {
            return;
        }
        self.guarded(|finder| walk_pat(finder, arena, id));
    }

    fn visit_function(&mut self, arena: &AstArena, id: FnId) {
        self.guarded(|finder| walk_function(finder, arena, id));
    }

    fn visit_class(&mut self, arena: &AstArena, id: ClassId) {
        self.guarded(|finder| walk_class(finder, arena, id));
    }
}
