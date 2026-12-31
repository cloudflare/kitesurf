// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Single-pass lexical reference scan for TDZ flags.

mod early_functions;
mod patterns;

use alloc::vec::Vec;

pub(crate) use patterns::reads_class_name_early;

use crate::collections::FxHashMap;
use smallvec::SmallVec;

use crate::small_map::SmallMap;

use crate::compiler::analyze::walk::{BodyScanner, SMALL_TRACKER, Visit, visit_expr};
use super::{BindingKind, LexDecl};
use crate::atom::Atom;
use crate::parser::ast::visit::AstVisitor;
use crate::parser::ast::*;
use patterns::drop_needless_checks;

#[derive(Clone)]
enum RefTracker {
    Small(SmallVec<[(Atom, u32); SMALL_TRACKER]>),
    Large(FxHashMap<Atom, u32>),
    Found(FoundNames),
}

/// Lists the known names that a piece of code refers to. One table serves many pieces, and a
/// piece costs only what it contains.
#[derive(Clone, Default)]
struct FoundNames {
    /// The number of the piece that referred to each name last.
    last: FxHashMap<Atom, u32>,
    piece: u32,
    found: Vec<Atom>,
}

impl RefTracker {
    #[optimize(size)]
    fn new(atoms: impl Iterator<Item = Atom>) -> Self {
        let mut few: SmallVec<[(Atom, u32); SMALL_TRACKER]> = SmallVec::new();
        let mut atoms = atoms.map(|atom| (atom, u32::MAX));
        while let Some(entry) = atoms.next() {
            #[cfg(test)]
            crate::counters::add(crate::counters::Event::RefScan, few.len() as u32);
            if few.contains(&entry) {
                continue;
            }
            if few.len() == SMALL_TRACKER {
                return Self::Large(few.into_iter().chain([entry]).chain(atoms).collect());
            }
            few.push(entry);
        }
        Self::Small(few)
    }

    #[inline]
    fn note(&mut self, atom: Atom, start: u32) {
        match self {
            Self::Small(entries) => {
                for entry in entries.iter_mut() {
                    if entry.0 == atom {
                        if start < entry.1 {
                            entry.1 = start;
                        }
                        return;
                    }
                }
            }
            Self::Large(map) => {
                if let Some(slot) = map.get_mut(&atom)
                    && start < *slot
                {
                    *slot = start;
                }
            }
            Self::Found(names) => {
                if let Some(last) = names.last.get_mut(&atom)
                    && *last != names.piece
                {
                    *last = names.piece;
                    names.found.push(atom);
                }
            }
        }
    }

    #[optimize(size)]
    fn min_start(&self, atom: Atom) -> u32 {
        match self {
            Self::Small(entries) => entries
                .iter()
                .find(|&&(existing, _)| existing == atom)
                .map_or(u32::MAX, |&(_, min)| min),
            Self::Large(map) => map.get(&atom).copied().unwrap_or(u32::MAX),
            Self::Found(_) => u32::MAX,
        }
    }

    #[optimize(size)]
    fn note_all(&mut self, start: u32) {
        match self {
            Self::Small(entries) => {
                for entry in entries.iter_mut() {
                    if start < entry.1 {
                        entry.1 = start;
                    }
                }
            }
            Self::Large(map) => {
                for min in map.values_mut() {
                    if start < *min {
                        *min = start;
                    }
                }
            }
            Self::Found(names) => {
                names.found.clear();
                names.found.extend(names.last.keys().copied());
            }
        }
    }
}

impl Visit for RefTracker {
    fn identifier(&mut self, atom: Atom, start: u32) {
        self.note(atom, start);
    }

    #[optimize(size)]
    fn eval_call(&mut self, start: u32) {
        self.note_all(start);
    }
}

/// Tracks lexical and function references in one body walk. Top-level function declarations
/// count only for lexical references; propagation walks their bodies when reached.
struct MergedTracker {
    lexical: RefTracker,
    functions: RefTracker,
    skip_functions: bool,
}

impl Visit for MergedTracker {
    fn identifier(&mut self, atom: Atom, start: u32) {
        self.lexical.note(atom, start);
        if !self.skip_functions {
            self.functions.note(atom, start);
        }
    }

    #[optimize(size)]
    fn eval_call(&mut self, start: u32) {
        self.lexical.note_all(start);
        if !self.skip_functions {
            self.functions.note_all(start);
        }
    }
}

/// Returns true when `expr` reads any of `atoms` or performs a direct eval.
#[optimize(size)]
pub(crate) fn expr_references_any(
    arena: &AstArena,
    expr: ExprId,
    atoms: &[Atom],
    eval_atom: Atom,
) -> bool {
    if atoms.is_empty() {
        return false;
    }
    let mut tracker = RefTracker::new(atoms.iter().copied());
    visit_expr(arena, expr, eval_atom, &mut tracker);
    atoms
        .iter()
        .any(|&atom| tracker.min_start(atom) != u32::MAX)
}

/// Sets TDZ flags for lexical declarations from one statement list.
#[optimize(size)]
pub(crate) fn analyze_lexicals(
    arena: &AstArena,
    stmts: &[StmtId],
    decls: &mut [LexDecl],
    eval_atom: Atom,
) {
    let is_eligible = |decl: &LexDecl| decl.kind.is_lexical() && decl.kind != BindingKind::Function;
    let eligible = || decls.iter().filter(|decl| is_eligible(decl));
    let Some(max_init) = eligible().map(|decl| decl.init_pos).max() else {
        return;
    };
    let function_name = |stmt: StmtId| match &arena.stmt(stmt).kind {
        StmtKind::FunctionDecl { func } => arena.functions[func.0 as usize].name,
        _ => None,
    };
    let functions: SmallMap<Atom, StmtId> = stmts
        .iter()
        .filter(|&&stmt| !stmt.is_none())
        .filter_map(|&stmt| function_name(stmt).map(|name| (name, stmt)))
        .collect();
    let mut tracker = MergedTracker {
        lexical: RefTracker::new(eligible().map(|decl| decl.atom)),
        functions: RefTracker::new(functions.keys().copied()),
        skip_functions: false,
    };
    for &stmt in stmts {
        if stmt.is_none() {
            continue;
        }
        let node = arena.stmt(stmt);
        if node.span.start >= max_init {
            break;
        }
        if matches!(
            &node.kind,
            StmtKind::Empty
                | StmtKind::Break { .. }
                | StmtKind::Continue { .. }
                | StmtKind::Debugger
        ) {
            continue;
        }
        tracker.skip_functions = matches!(&node.kind, StmtKind::FunctionDecl { .. });
        BodyScanner::new(&mut tracker, max_init, eval_atom).visit_stmt(arena, stmt);
    }
    let MergedTracker {
        lexical,
        functions: start_of,
        ..
    } = tracker;
    for decl in decls.iter_mut() {
        let read_early = lexical.min_start(decl.atom) < decl.init_pos;
        decl.needs_tdz |= is_eligible(decl) && read_early;
    }
    early_functions::keep_checks(arena, stmts, decls, &functions, start_of, eval_atom);
    if !decls.iter().any(|decl| decl.needs_tdz) {
        return;
    }
    for &stmt in stmts {
        if let StmtKind::VarDecl { kind, decls: list } = arena.stmt(stmt).kind {
            let plain_lex = matches!(kind, VarKind::Let | VarKind::Const);
            for decl in arena.declarators(list) {
                let pattern = (decl.pat, decl.init);
                drop_needless_checks(arena, pattern, plain_lex, &lexical, decls, eval_atom);
            }
        }
    }
}

/// Keeps TDZ checks until the switch ends at `end` for a declaration that a case test or
/// another case refers to, since either can run when the declaration did not.
#[optimize(size)]
pub(crate) fn analyze_switch_lexicals(
    arena: &AstArena,
    cases: &[(ExprId, Range)],
    end: u32,
    decls: &mut [LexDecl],
    eval_atom: Atom,
) {
    if decls.is_empty() {
        return;
    }
    let unread = RefTracker::new(decls.iter().map(|decl| decl.atom));
    let mut tests_tracker = unread.clone();
    let mut bodies = Vec::with_capacity(cases.len());
    {
        let mut tests = BodyScanner::new(&mut tests_tracker, end, eval_atom);
        for &(test, body) in cases {
            tests.visit_expr(arena, test);
            let stmts = arena.stmt_items(body);
            let Some(&last) = stmts.last() else {
                continue;
            };
            let mut scan_tracker = unread.clone();
            {
                let mut scan = BodyScanner::new(&mut scan_tracker, end, eval_atom);
                for &stmt in stmts {
                    scan.visit_stmt(arena, stmt);
                }
            }
            bodies.push((arena.stmt(last).span.end, scan_tracker));
        }
    }
    for decl in decls.iter_mut() {
        if !decl.kind.is_lexical() || decl.kind == BindingKind::Function {
            continue;
        }
        // Cases before the declaration are ordinary early references.
        let later = bodies
            .iter()
            .filter(|(body_end, _)| *body_end >= decl.init_pos)
            .skip(1);
        let shared = later
            .map(|(_, tracker)| tracker)
            .chain([&tests_tracker])
            .any(|tracker| tracker.min_start(decl.atom) != u32::MAX);
        if shared {
            decl.init_pos = end;
            decl.needs_tdz = true;
        }
    }
}

#[optimize(size)]
fn mark_tdz(decls: &mut [LexDecl], tracker: &RefTracker) {
    for decl in decls.iter_mut() {
        decl.needs_tdz = tracker.min_start(decl.atom) < decl.init_pos;
    }
}

/// Sets TDZ flags for the names of parameters, or of the one of `catch`, that are read too early.
/// Each `init_pos` has to be the end of the parameter that binds the name.
#[optimize(size)]
pub(crate) fn analyze_params(
    arena: &AstArena,
    params: impl Iterator<Item = PatId> + Clone,
    decls: &mut [LexDecl],
    eval_atom: Atom,
) {
    let Some(max_pos) = decls.iter().map(|decl| decl.init_pos).max() else {
        return;
    };
    let mut tracker = RefTracker::new(decls.iter().map(|decl| decl.atom));
    {
        let mut scanner = BodyScanner::new(&mut tracker, max_pos, eval_atom);
        for param in params.clone() {
            scanner.visit_pat(arena, param);
        }
    }
    mark_tdz(decls, &tracker);
    for param in params {
        let pattern = (param, ExprId::NONE);
        drop_needless_checks(arena, pattern, false, &tracker, decls, eval_atom);
    }
}

/// Sets TDZ flags for a declaration list from its initializer and pattern-default
/// expressions. `decls` entries must already have `init_pos` set to the end of their
/// declarator's initializer, or `pat.span.end` when there is no initializer.
#[optimize(size)]
pub(crate) fn analyze_for_decl_lexicals(
    arena: &AstArena,
    decls: Range,
    out: &mut [LexDecl],
    eval_atom: Atom,
) {
    let Some(max_pos) = out.iter().map(|decl| decl.init_pos).max() else {
        return;
    };
    let mut tracker = RefTracker::new(out.iter().map(|decl| decl.atom));
    {
        let mut scanner = BodyScanner::new(&mut tracker, max_pos, eval_atom);
        for decl in arena.declarators(decls) {
            scanner.visit_pat(arena, decl.pat);
            scanner.visit_expr(arena, decl.init);
        }
    }
    mark_tdz(out, &tracker);
    for decl in arena.declarators(decls) {
        let pattern = (decl.pat, decl.init);
        drop_needless_checks(arena, pattern, false, &tracker, out, eval_atom);
    }
}
