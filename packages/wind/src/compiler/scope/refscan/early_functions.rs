// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A function declaration can run before a `let` that stands above it in the source, so the
//! position of a reference does not show that the `let` has its value.

use core::cmp::Reverse;
use alloc::collections::BinaryHeap;
use alloc::vec::Vec;

use crate::small_map::SmallMap;

use super::{FoundNames, LexDecl, RefTracker};
use crate::atom::Atom;
use crate::compiler::scope::BindingKind;
use crate::compiler::scope::visit_stmt;
use crate::parser::ast::*;

/// Keeps the checks of a declaration until its block ends when a function that refers to it
/// may be called earlier, by a statement or by another such function.
#[optimize(size)]
pub(super) fn keep_checks(
    arena: &AstArena,
    stmts: &[StmtId],
    decls: &mut [LexDecl],
    functions: &SmallMap<Atom, StmtId>,
    mut start_of: RefTracker,
    eval_atom: Atom,
) {
    let mut waiting: BinaryHeap<_> = functions
        .keys()
        .map(|&name| Reverse((start_of.min_start(name), name.0)))
        .filter(|Reverse((start, _))| *start != u32::MAX)
        .collect();
    if waiting.is_empty() {
        return;
    }
    let lexical: SmallMap<Atom, usize> = decls
        .iter()
        .enumerate()
        .filter(|(_, decl)| decl.kind.is_lexical() && decl.kind != BindingKind::Function)
        .map(|(index, decl)| (decl.atom, index))
        .collect();
    let end = stmts.last().map_or(0, |&last| arena.stmt(last).span.end);
    let names = functions.keys().chain(lexical.keys());
    let mut tracker = RefTracker::Found(FoundNames {
        last: names.map(|&name| (name, 0)).collect(),
        ..FoundNames::default()
    });
    // The earliest one comes first, so no function needs a second look.
    while let Some(Reverse((start, name))) = waiting.pop() {
        let Some(&function) = functions.get(&Atom(name)) else {
            continue;
        };
        if let RefTracker::Found(found) = &mut tracker {
            found.piece += 1;
        }
        visit_stmt(arena, function, eval_atom, &mut tracker);
        let found = match &mut tracker {
            RefTracker::Found(found) => core::mem::take(&mut found.found),
            _ => Vec::new(),
        };
        for name in found {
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
