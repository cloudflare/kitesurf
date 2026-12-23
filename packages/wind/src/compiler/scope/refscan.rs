// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Single-pass lexical reference scan for TDZ flags.

mod early_functions;
mod patterns;

pub(crate) use patterns::reads_class_name_early;

use rustc_hash::FxHashMap;
use smallvec::{SmallVec, smallvec};

use super::{BindingKind, LexDecl};
use crate::atom::Atom;
use crate::compiler::expr::unwrap_paren;
use crate::parser::ast::visit::{AstVisitor, walk_class, walk_expr, walk_function, walk_stmt};
use crate::parser::ast::*;
use patterns::drop_needless_checks;

/// Receives what a walk over statements and expressions finds. Nested functions and classes are
/// walked like the code around them.
pub(crate) trait Visit {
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

const SMALL_TRACKER: usize = 16;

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
    fn new(atoms: impl Iterator<Item = Atom>) -> Self {
        let mut few: SmallVec<[(Atom, u32); SMALL_TRACKER]> = SmallVec::new();
        let mut atoms = atoms.map(|atom| (atom, u32::MAX));
        while let Some(entry) = atoms.next() {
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

    fn eval_call(&mut self, start: u32) {
        self.note_all(start);
    }
}

struct Children<'a>(&'a mut Pending);

impl AstVisitor for Children<'_> {
    fn visit_expr(&mut self, _: &AstArena, id: ExprId) {
        self.0.push(id);
    }
}

struct BodyScanner<'a, V> {
    arena: &'a AstArena,
    tracker: V,
    max_pos: u32,
    eval_atom: Atom,
}

impl<'a, V> BodyScanner<'a, V> {
    fn new(arena: &'a AstArena, tracker: V, max_pos: u32, eval_atom: Atom) -> Self {
        Self {
            arena,
            tracker,
            max_pos,
            eval_atom,
        }
    }
}

impl<V: Visit> AstVisitor for BodyScanner<'_, V> {
    fn visit_stmt(&mut self, arena: &AstArena, id: StmtId) {
        if id.is_none() {
            return;
        }
        let node = arena.stmt(id);
        if node.span.start >= self.max_pos {
            return;
        }
        match &node.kind {
            StmtKind::VarDecl { kind, decls } => self.declarators(arena, *kind, *decls),
            StmtKind::If { .. } => self.if_chain(arena, id),
            StmtKind::For {
                init,
                test,
                update,
                body,
            } => {
                self.for_init(arena, init);
                self.tracker.enter_loop();
                self.visit_expr(arena, *test);
                self.visit_expr(arena, *update);
                self.visit_stmt(arena, *body);
                self.tracker.leave_loop();
            }
            StmtKind::ForIn { left, right, body }
            | StmtKind::ForOf {
                left, right, body, ..
            } => {
                self.head(arena, left);
                self.visit_expr(arena, *right);
                self.tracker.enter_loop();
                self.visit_stmt(arena, *body);
                self.tracker.leave_loop();
            }
            StmtKind::While { test, body } => {
                self.tracker.enter_loop();
                self.visit_expr(arena, *test);
                self.visit_stmt(arena, *body);
                self.tracker.leave_loop();
            }
            StmtKind::DoWhile { body, test } => {
                self.tracker.enter_loop();
                self.visit_stmt(arena, *body);
                self.visit_expr(arena, *test);
                self.tracker.leave_loop();
            }
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => {
                self.visit_stmt(arena, *block);
                if let Some(clause) = handler {
                    self.tracker.catch_param(arena, clause.param);
                    self.visit_pat(arena, clause.param);
                    self.visit_stmt(arena, clause.body);
                }
                self.visit_stmt(arena, *finalizer);
            }
            StmtKind::With { object, body } => {
                self.tracker.with_statement();
                self.visit_expr(arena, *object);
                self.visit_stmt(arena, *body);
            }
            StmtKind::Labeled { .. } => self.labeled(arena, id),
            _ => walk_stmt(self, arena, id),
        }
    }

    fn visit_expr(&mut self, arena: &AstArena, root: ExprId) {
        let mut pending: Pending = smallvec![root];
        let mut children: Pending = SmallVec::new();
        while let Some(id) = pending.pop() {
            if id.is_none() {
                continue;
            }
            let node = arena.expr(id);
            if node.span.start >= self.max_pos {
                continue;
            }
            self.tracker.expr(arena, id);
            match &node.kind {
                ExprKind::Identifier(atom) => {
                    self.tracker.identifier(*atom, node.span.start);
                    continue;
                }
                ExprKind::Array { elems } => {
                    for elem in arena.array_elems(*elems) {
                        if let ArrayElem::Expr(e) = elem {
                            pending.push(*e);
                        }
                    }
                    continue;
                }
                ExprKind::Object { props } => {
                    self.object_props(arena, *props, &mut pending);
                    continue;
                }
                ExprKind::TaggedTemplate { tag, parts } => {
                    pending.push(*tag);
                    for part in arena.template_parts(*parts).iter().rev() {
                        if let TemplatePart::Expr(e) = part {
                            pending.push(*e);
                        }
                    }
                    continue;
                }
                ExprKind::Function(func) | ExprKind::Arrow(func) => {
                    self.visit_function(arena, *func);
                    continue;
                }
                ExprKind::Class(class) => {
                    self.visit_class(arena, *class);
                    continue;
                }
                ExprKind::Call { callee, .. } => {
                    let id = unwrap_paren(arena, *callee);
                    if matches!(
                        arena.expr(id).kind,
                        ExprKind::Identifier(atom) if atom == self.eval_atom
                    ) {
                        self.tracker.eval_call(node.span.start);
                    }
                }
                _ => {}
            }
            children.clear();
            walk_expr(&mut Children(&mut children), arena, id);
            while let Some(child) = children.pop() {
                pending.push(child);
            }
        }
    }

    fn visit_function(&mut self, arena: &AstArena, id: FnId) {
        self.tracker.closure();
        walk_function(self, arena, id);
    }

    fn visit_class(&mut self, arena: &AstArena, id: ClassId) {
        self.tracker.closure();
        walk_class(self, arena, id);
    }
}

impl<V: Visit> BodyScanner<'_, V> {
    fn declarators(&mut self, arena: &AstArena, kind: VarKind, decls: Range) {
        for decl in arena.declarators(decls) {
            self.tracker.declarator(arena, kind, decl);
            self.visit_pat(arena, decl.pat);
            self.visit_expr(arena, decl.init);
        }
    }

    fn for_init(&mut self, arena: &AstArena, init: &ForInit) {
        match init {
            ForInit::None => {}
            ForInit::Expr(expr) => self.visit_expr(arena, *expr),
            ForInit::Var(kind, decls) => self.declarators(arena, *kind, *decls),
        }
    }

    fn if_chain(&mut self, arena: &AstArena, first: StmtId) {
        let mut cur = first;
        loop {
            let node = arena.stmt(cur);
            if node.span.start >= self.max_pos {
                return;
            }
            let (test, consequent, alternate) = match node.kind {
                StmtKind::If {
                    test,
                    consequent,
                    alternate,
                } => (test, consequent, alternate),
                _ => {
                    self.visit_stmt(arena, cur);
                    return;
                }
            };
            self.visit_expr(arena, test);
            self.visit_stmt(arena, consequent);
            if alternate.is_none() {
                return;
            }
            cur = alternate;
        }
    }

    fn labeled(&mut self, arena: &AstArena, first: StmtId) {
        let mut cur = first;
        loop {
            if cur.is_none() {
                return;
            }
            let inner = arena.stmt(cur);
            if inner.span.start >= self.max_pos {
                return;
            }
            let StmtKind::Labeled { body, .. } = inner.kind else {
                self.visit_stmt(arena, cur);
                return;
            };
            cur = body;
        }
    }

    fn head(&mut self, arena: &AstArena, head: &ForHead) {
        self.tracker.loop_head(arena, head);
        match head {
            ForHead::Var(_, decls) => {
                for d in arena.declarators(*decls) {
                    self.visit_pat(arena, d.pat);
                }
            }
            ForHead::Expr(e) => self.visit_expr(arena, *e),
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
                    self.visit_prop_key(arena, key);
                    self.visit_function(arena, *func);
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
pub(crate) fn visit_function<V: Visit>(
    arena: &AstArena,
    id: FnId,
    eval_atom: Atom,
    visitor: V,
) -> V {
    let mut scanner = BodyScanner::new(arena, visitor, u32::MAX, eval_atom);
    walk_function(&mut scanner, arena, id);
    scanner.tracker
}

pub(crate) fn visit_expr<V: Visit>(
    arena: &AstArena,
    expr: ExprId,
    eval_atom: Atom,
    visitor: V,
) -> V {
    let mut scanner = BodyScanner::new(arena, visitor, u32::MAX, eval_atom);
    scanner.visit_expr(arena, expr);
    scanner.tracker
}

/// Returns true when `expr` reads any of `atoms` or performs a direct eval.
pub(crate) fn expr_references_any(
    arena: &AstArena,
    expr: ExprId,
    atoms: &[Atom],
    eval_atom: Atom,
) -> bool {
    if atoms.is_empty() {
        return false;
    }
    let tracker = RefTracker::new(atoms.iter().copied());
    let tracker = visit_expr(arena, expr, eval_atom, tracker);
    atoms
        .iter()
        .any(|&atom| tracker.min_start(atom) != u32::MAX)
}

/// Sets TDZ flags for lexical declarations from one statement list.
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
    let tracker = RefTracker::new(eligible().map(|decl| decl.atom));
    let mut scanner = BodyScanner::new(arena, tracker, max_init, eval_atom);
    for &stmt in stmts {
        if !stmt.is_none() && arena.stmt(stmt).span.start >= max_init {
            break;
        }
        scanner.visit_stmt(arena, stmt);
    }
    for decl in decls.iter_mut() {
        let read_early = scanner.tracker.min_start(decl.atom) < decl.init_pos;
        decl.needs_tdz |= is_eligible(decl) && read_early;
    }
    early_functions::keep_checks(arena, stmts, decls, max_init, eval_atom);
    if !decls.iter().any(|decl| decl.needs_tdz) {
        return;
    }
    for &stmt in stmts {
        if let StmtKind::VarDecl { decls: list, .. } = arena.stmt(stmt).kind {
            for decl in arena.declarators(list) {
                let pattern = (decl.pat, decl.init);
                drop_needless_checks(arena, pattern, &scanner.tracker, decls, eval_atom);
            }
        }
    }
}

/// Keeps TDZ checks until the switch ends at `end` for a declaration that a case test or
/// another case refers to, since either can run when the declaration did not.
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
    let scanner = || BodyScanner::new(arena, unread.clone(), end, eval_atom);
    let mut tests = scanner();
    let mut bodies = Vec::with_capacity(cases.len());
    for &(test, body) in cases {
        tests.visit_expr(arena, test);
        let stmts = arena.stmt_items(body);
        let Some(&last) = stmts.last() else {
            continue;
        };
        let mut scan = scanner();
        for &stmt in stmts {
            scan.visit_stmt(arena, stmt);
        }
        bodies.push((arena.stmt(last).span.end, scan.tracker));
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
            .chain([&tests.tracker])
            .any(|tracker| tracker.min_start(decl.atom) != u32::MAX);
        if shared {
            decl.init_pos = end;
            decl.needs_tdz = true;
        }
    }
}

fn mark_tdz(decls: &mut [LexDecl], tracker: &RefTracker) {
    for decl in decls.iter_mut() {
        decl.needs_tdz = tracker.min_start(decl.atom) < decl.init_pos;
    }
}

/// Sets TDZ flags for the names of parameters, or of the one of `catch`, that are read too early.
/// Each `init_pos` has to be the end of the parameter that binds the name.
pub(crate) fn analyze_params(
    arena: &AstArena,
    params: impl Iterator<Item = PatId> + Clone,
    decls: &mut [LexDecl],
    eval_atom: Atom,
) {
    let Some(max_pos) = decls.iter().map(|decl| decl.init_pos).max() else {
        return;
    };
    let tracker = RefTracker::new(decls.iter().map(|decl| decl.atom));
    let mut scanner = BodyScanner::new(arena, tracker, max_pos, eval_atom);
    for param in params.clone() {
        scanner.visit_pat(arena, param);
    }
    mark_tdz(decls, &scanner.tracker);
    for param in params {
        let pattern = (param, ExprId::NONE);
        drop_needless_checks(arena, pattern, &scanner.tracker, decls, eval_atom);
    }
}

/// Sets TDZ flags for a declaration list from its initializer and pattern-default
/// expressions. `decls` entries must already have `init_pos` set to the end of their
/// declarator's initializer, or `pat.span.end` when there is no initializer.
pub(crate) fn analyze_for_decl_lexicals(
    arena: &AstArena,
    decls: Range,
    out: &mut [LexDecl],
    eval_atom: Atom,
) {
    let Some(max_pos) = out.iter().map(|decl| decl.init_pos).max() else {
        return;
    };
    let tracker = RefTracker::new(out.iter().map(|decl| decl.atom));
    let mut scanner = BodyScanner::new(arena, tracker, max_pos, eval_atom);
    for decl in arena.declarators(decls) {
        scanner.visit_pat(arena, decl.pat);
        scanner.visit_expr(arena, decl.init);
    }
    mark_tdz(out, &scanner.tracker);
    for decl in arena.declarators(decls) {
        let pattern = (decl.pat, decl.init);
        drop_needless_checks(arena, pattern, &scanner.tracker, out, eval_atom);
    }
}
