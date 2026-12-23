// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A function declaration can run before a `let` that stands above it in the source, so the
//! position of a reference does not show that the `let` has its value.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use rustc_hash::FxHashMap;

use super::{BodyScanner, FoundNames, LexDecl, RefTracker};
use crate::atom::Atom;
use crate::compiler::scope::BindingKind;
use crate::parser::ast::visit::AstVisitor;
use crate::parser::ast::*;

/// Keeps the checks of a declaration until its block ends when a function that refers to it
/// may be called earlier, by a statement or by another such function.
pub(super) fn keep_checks(
    arena: &AstArena,
    stmts: &[StmtId],
    decls: &mut [LexDecl],
    max_init: u32,
    eval_atom: Atom,
) {
    let function_name = |stmt: StmtId| match &arena.stmt(stmt).kind {
        StmtKind::FunctionDecl { func } => arena.functions[func.0 as usize].name,
        _ => None,
    };
    let functions: FxHashMap<Atom, StmtId> = stmts
        .iter()
        .filter_map(|&stmt| function_name(stmt).map(|name| (name, stmt)))
        .collect();
    if functions.is_empty() {
        return;
    }
    let mut first = BodyScanner::new(
        arena,
        RefTracker::new(functions.keys().copied()),
        max_init,
        eval_atom,
    );
    for &stmt in stmts {
        if arena.stmt(stmt).span.start >= max_init {
            break;
        }
        if function_name(stmt).is_none() {
            first.visit_stmt(arena, stmt);
        }
    }
    let mut start_of = first.tracker;
    let mut waiting: BinaryHeap<_> = functions
        .keys()
        .map(|&name| Reverse((start_of.min_start(name), name.0)))
        .filter(|Reverse((start, _))| *start != u32::MAX)
        .collect();
    if waiting.is_empty() {
        return;
    }
    let lexical: FxHashMap<Atom, usize> = decls
        .iter()
        .enumerate()
        .filter(|(_, decl)| decl.kind.is_lexical() && decl.kind != BindingKind::Function)
        .map(|(index, decl)| (decl.atom, index))
        .collect();
    let end = stmts.last().map_or(0, |&last| arena.stmt(last).span.end);
    let names = functions.keys().chain(lexical.keys());
    let mut bodies = BodyScanner::new(
        arena,
        RefTracker::Found(FoundNames {
            last: names.map(|&name| (name, 0)).collect(),
            ..FoundNames::default()
        }),
        u32::MAX,
        eval_atom,
    );
    // The earliest one comes first, so no function needs a second look.
    while let Some(Reverse((start, name))) = waiting.pop() {
        let Some(&function) = functions.get(&Atom(name)) else {
            continue;
        };
        for name in bodies.names_in(function) {
            if functions.contains_key(&name) && start_of.min_start(name) > start {
                start_of.note(name, start);
                waiting.push(Reverse((start, name.0)));
            }
            if let Some(decl) = lexical.get(&name).and_then(|&index| decls.get_mut(index))
                && start < decl.init_pos
            {
                decl.init_pos = end;
                decl.needs_tdz = true;
            }
        }
    }
}

impl BodyScanner<'_, RefTracker> {
    fn names_in(&mut self, function: StmtId) -> Vec<Atom> {
        if let RefTracker::Found(names) = &mut self.tracker {
            names.piece += 1;
        }
        let arena = self.arena;
        self.visit_stmt(arena, function);
        match &mut self.tracker {
            RefTracker::Found(names) => std::mem::take(&mut names.found),
            _ => Vec::new(),
        }
    }
}
