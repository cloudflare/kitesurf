// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Single-pass lexical reference scan for TDZ flags.

mod early_functions;
mod patterns;

pub(crate) use patterns::reads_class_name_early;

use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use super::{BindingKind, LexDecl};
use patterns::drop_needless_checks;
use crate::atom::Atom;
use crate::parser::ast::*;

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
    fn closure_end(&mut self) {}
    fn enter_loop(&mut self) {}
    fn leave_loop(&mut self) {}
}

#[derive(Clone)]
enum RefTracker {
    Small(SmallVec<[(Atom, u32); 16]>),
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
        let mut map: FxHashMap<Atom, u32> = FxHashMap::default();
        for atom in atoms {
            map.entry(atom).or_insert(u32::MAX);
        }
        if map.len() <= 16 {
            return Self::Small(map.into_iter().collect());
        }
        Self::Large(map)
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

struct BodyScanner<'a, V> {
    arena: &'a AstArena,
    tracker: V,
    max_pos: u32,
    eval_atom: Atom,
}

impl<V: Visit> BodyScanner<'_, V> {
    fn stmt(&mut self, id: StmtId) {
        if id.is_none() {
            return;
        }
        let arena = self.arena;
        let node = arena.stmt(id);
        if node.span.start >= self.max_pos {
            return;
        }
        match &node.kind {
            StmtKind::Block { body } => {
                for &s in arena.stmt_items(*body) {
                    self.stmt(s);
                }
            }
            StmtKind::Expr { expr } => self.expr(*expr),
            StmtKind::VarDecl { kind, decls } => self.declarators(*kind, *decls),
            StmtKind::If { .. } => self.if_chain(id),
            StmtKind::For {
                init,
                test,
                update,
                body,
            } => {
                match init {
                    ForInit::Expr(e) => self.expr(*e),
                    ForInit::Var(kind, decls) => self.declarators(*kind, *decls),
                    ForInit::None => {}
                }
                self.tracker.enter_loop();
                self.expr(*test);
                self.expr(*update);
                self.stmt(*body);
                self.tracker.leave_loop();
            }
            StmtKind::ForIn { left, right, body }
            | StmtKind::ForOf {
                left, right, body, ..
            } => {
                self.head(left);
                self.expr(*right);
                self.tracker.enter_loop();
                self.stmt(*body);
                self.tracker.leave_loop();
            }
            StmtKind::While { test, body } => {
                self.tracker.enter_loop();
                self.expr(*test);
                self.stmt(*body);
                self.tracker.leave_loop();
            }
            StmtKind::DoWhile { body, test } => {
                self.tracker.enter_loop();
                self.stmt(*body);
                self.expr(*test);
                self.tracker.leave_loop();
            }
            StmtKind::Switch {
                discriminant,
                cases,
            } => {
                self.expr(*discriminant);
                for case in arena.cases(*cases) {
                    self.expr(case.test);
                    for &s in arena.stmt_items(case.consequent) {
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
                    self.tracker.catch_param(arena, clause.param);
                    self.binding_pat(clause.param);
                    self.stmt(clause.body);
                }
                self.stmt(*finalizer);
            }
            StmtKind::Throw { arg } | StmtKind::Return { arg } => self.expr(*arg),
            StmtKind::With { object, body } => {
                self.tracker.with_statement();
                self.expr(*object);
                self.stmt(*body);
            }
            StmtKind::Labeled { body, .. } => {
                let mut cur = *body;
                loop {
                    if cur.is_none() {
                        return;
                    }
                    let inner = arena.stmt(cur);
                    if inner.span.start >= self.max_pos {
                        return;
                    }
                    let StmtKind::Labeled { body, .. } = inner.kind else {
                        self.stmt(cur);
                        return;
                    };
                    cur = body;
                }
            }
            StmtKind::FunctionDecl { func } => self.function(*func),
            StmtKind::ClassDecl { class } => self.class(*class),
            StmtKind::Empty
            | StmtKind::Break { .. }
            | StmtKind::Continue { .. }
            | StmtKind::Debugger => {}
        }
    }

    fn declarators(&mut self, kind: VarKind, decls: Range) {
        let arena = self.arena;
        for decl in arena.declarators(decls) {
            self.tracker.declarator(arena, kind, decl);
            self.binding_pat(decl.pat);
            self.expr(decl.init);
        }
    }

    fn if_chain(&mut self, first: StmtId) {
        let arena = self.arena;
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
                    self.stmt(cur);
                    return;
                }
            };
            self.expr(test);
            self.stmt(consequent);
            if alternate.is_none() {
                return;
            }
            cur = alternate;
        }
    }

    fn head(&mut self, head: &ForHead) {
        self.tracker.loop_head(self.arena, head);
        match head {
            ForHead::Var(_, decls) => {
                for d in self.arena.declarators(*decls) {
                    self.binding_pat(d.pat);
                }
            }
            ForHead::Expr(e) => self.expr(*e),
        }
    }

    /// Visits expression positions inside a binding pattern, skipping bound names.
    fn binding_pat(&mut self, id: PatId) {
        if id.is_none() {
            return;
        }
        let arena = self.arena;
        let node = arena.pat(id);
        match &node.kind {
            PatKind::Ident(_) => {}
            PatKind::Array { elems } => {
                for &p in arena.pat_items(*elems) {
                    self.binding_pat(p);
                }
            }
            PatKind::Object { props } => {
                for prop in arena.pat_props(*props) {
                    match prop {
                        PatProp::KeyValue { key, value } => {
                            self.prop_key(key);
                            self.binding_pat(*value);
                        }
                        PatProp::Shorthand { init, .. } => self.expr(*init),
                        PatProp::Rest(rest) => self.binding_pat(*rest),
                    }
                }
            }
            PatKind::Default { pat, init } => {
                self.binding_pat(*pat);
                self.expr(*init);
            }
            PatKind::Rest(inner) => self.binding_pat(*inner),
        }
    }

    fn prop_key(&mut self, key: &PropKey) {
        if let PropKey::Computed(e) = key {
            self.expr(*e);
        }
    }

    fn object_props(&mut self, props: Range, pending: &mut Vec<(ExprId, bool)>) {
        let arena = self.arena;
        for prop_id in arena.prop_items(props).iter().rev() {
            match &arena.props[prop_id.0 as usize] {
                PropAst::Init { key, value, .. } => {
                    pending.push((*value, false));
                    if let PropKey::Computed(e) = key {
                        pending.push((*e, false));
                    }
                }
                PropAst::Method { key, func, .. } => {
                    self.prop_key(key);
                    self.function(*func);
                }
                PropAst::Spread { arg } => pending.push((*arg, false)),
                PropAst::CoverInitialized { name, init } => {
                    // The name has no position of its own, and nothing stands between the two.
                    self.tracker.identifier(*name, arena.expr(*init).span.start);
                    pending.push((*init, false));
                }
            }
        }
    }

    fn function(&mut self, id: FnId) {
        self.tracker.closure();
        self.function_parts(id);
        self.tracker.closure_end();
    }

    fn function_parts(&mut self, id: FnId) {
        let arena = self.arena;
        let node = &arena.functions[id.0 as usize];
        for &p in arena.pat_items(node.params) {
            self.binding_pat(p);
        }
        for &s in arena.stmt_items(node.body) {
            self.stmt(s);
        }
        self.expr(node.expr_body);
    }

    fn class(&mut self, id: ClassId) {
        self.tracker.closure();
        let arena = self.arena;
        let node = &arena.classes[id.0 as usize];
        self.expr(node.heritage);
        for elem in arena.class_elems(node.elems) {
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
                    for &s in arena.stmt_items(*body) {
                        self.stmt(s);
                    }
                }
            }
        }
        self.tracker.closure_end();
    }

    fn template(&mut self, range: Range) {
        for part in self.arena.template_parts(range) {
            if let TemplatePart::Expr(e) = part {
                self.expr(*e);
            }
        }
    }

    fn expr(&mut self, root: ExprId) {
        let mut pending: Vec<(ExprId, bool)> = vec![(root, false)];
        while let Some((id, _)) = pending.pop() {
            if id.is_none() {
                continue;
            }
            let arena = self.arena;
            let node = arena.expr(id);
            if node.span.start >= self.max_pos {
                continue;
            }
            self.tracker.expr(arena, id);
            match &node.kind {
                ExprKind::Identifier(atom) => self.tracker.identifier(*atom, node.span.start),
                ExprKind::Array { elems } => {
                    for elem in arena.array_elems(*elems) {
                        if let ArrayElem::Expr(e) = elem {
                            pending.push((*e, false));
                        }
                    }
                }
                ExprKind::Object { props } => self.object_props(*props, &mut pending),
                ExprKind::Template { parts } => self.template(*parts),
                ExprKind::TaggedTemplate { tag, parts } => {
                    self.template(*parts);
                    pending.push((*tag, false));
                }
                ExprKind::Function(func) | ExprKind::Arrow(func) => self.function(*func),
                ExprKind::Class(class) => self.class(*class),
                ExprKind::Unary { arg, .. } | ExprKind::Update { arg, .. } => {
                    pending.push((*arg, false))
                }
                ExprKind::Binary { left, right, .. } | ExprKind::Logical { left, right, .. } => {
                    pending.push((*right, false));
                    pending.push((*left, false));
                }
                ExprKind::Assign { target, value, .. } => {
                    pending.push((*value, false));
                    pending.push((*target, false));
                }
                ExprKind::Conditional {
                    test,
                    consequent,
                    alternate,
                } => {
                    pending.push((*alternate, false));
                    pending.push((*consequent, false));
                    pending.push((*test, false));
                }
                ExprKind::Sequence { items } => {
                    for &e in arena.expr_items(*items).iter().rev() {
                        pending.push((e, false));
                    }
                }
                ExprKind::Member {
                    object, property, ..
                } => {
                    if let MemberProp::Expr(e) = property {
                        pending.push((*e, false));
                    }
                    pending.push((*object, false));
                }
                ExprKind::Call { callee, args, .. } => {
                    let mut id = *callee;
                    while let ExprKind::Paren { inner } = arena.expr(id).kind {
                        id = inner;
                    }
                    if matches!(arena.expr(id).kind, ExprKind::Identifier(atom) if atom == self.eval_atom)
                    {
                        self.tracker.eval_call(node.span.start);
                    }
                    for &a in arena.expr_items(*args).iter().rev() {
                        pending.push((a, false));
                    }
                    pending.push((*callee, false));
                }
                ExprKind::New { callee, args } => {
                    for &a in arena.expr_items(*args).iter().rev() {
                        pending.push((a, false));
                    }
                    pending.push((*callee, false));
                }
                ExprKind::Spread { arg } | ExprKind::Yield { arg, .. } => {
                    pending.push((*arg, false))
                }
                ExprKind::Await { arg } => pending.push((*arg, false)),
                ExprKind::ImportCall { args } => {
                    for &a in arena.expr_items(*args).iter().rev() {
                        pending.push((a, false));
                    }
                }
                ExprKind::Paren { inner } => pending.push((*inner, false)),
                _ => {}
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
    let mut scanner = BodyScanner {
        arena,
        tracker: visitor,
        max_pos: u32::MAX,
        eval_atom,
    };
    scanner.function_parts(id);
    scanner.tracker
}

pub(crate) fn visit_expr<V: Visit>(
    arena: &AstArena,
    expr: ExprId,
    eval_atom: Atom,
    visitor: V,
) -> V {
    let mut scanner = BodyScanner {
        arena,
        tracker: visitor,
        max_pos: u32::MAX,
        eval_atom,
    };
    scanner.expr(expr);
    scanner.tracker
}

/// Shows `visitor` the statements of a list that start in front of `end`.
pub(crate) fn visit_stmts<V: Visit>(
    arena: &AstArena,
    stmts: &[StmtId],
    end: u32,
    eval_atom: Atom,
    visitor: V,
) -> V {
    let mut scanner = BodyScanner {
        arena,
        tracker: visitor,
        max_pos: end,
        eval_atom,
    };
    for &stmt in stmts {
        scanner.stmt(stmt);
    }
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
    let mut atoms: SmallVec<[Atom; 8]> = SmallVec::new();
    let mut seen: FxHashSet<Atom> = FxHashSet::default();
    let mut max_init = 0u32;
    for decl in decls.iter() {
        if decl.kind.is_lexical() && decl.kind != BindingKind::Function {
            if decl.init_pos > max_init {
                max_init = decl.init_pos;
            }
            if seen.insert(decl.atom) {
                atoms.push(decl.atom);
            }
        }
    }
    if atoms.is_empty() {
        return;
    }
    let tracker = RefTracker::new(atoms.into_iter());
    let mut scanner = BodyScanner {
        arena,
        tracker,
        max_pos: max_init,
        eval_atom,
    };
    for &stmt in stmts {
        if !stmt.is_none() && arena.stmt(stmt).span.start >= max_init {
            break;
        }
        scanner.stmt(stmt);
    }
    for decl in decls.iter_mut() {
        let eligible = decl.kind.is_lexical() && decl.kind != BindingKind::Function;
        decl.needs_tdz |= eligible && scanner.tracker.min_start(decl.atom) < decl.init_pos;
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
    let scanner = || BodyScanner {
        arena,
        tracker: unread.clone(),
        max_pos: end,
        eval_atom,
    };
    let mut tests = scanner();
    let mut bodies = Vec::with_capacity(cases.len());
    for &(test, body) in cases {
        tests.expr(test);
        let stmts = arena.stmt_items(body);
        let Some(&last) = stmts.last() else {
            continue;
        };
        let mut scan = scanner();
        for &stmt in stmts {
            scan.stmt(stmt);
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
    let mut scanner = BodyScanner {
        arena,
        tracker,
        max_pos,
        eval_atom,
    };
    for param in params.clone() {
        scanner.binding_pat(param);
    }
    for decl in decls.iter_mut() {
        decl.needs_tdz = scanner.tracker.min_start(decl.atom) < decl.init_pos;
    }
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
    let mut scanner = BodyScanner {
        arena,
        tracker,
        max_pos,
        eval_atom,
    };
    for decl in arena.declarators(decls) {
        scanner.binding_pat(decl.pat);
        scanner.expr(decl.init);
    }
    for decl in out.iter_mut() {
        decl.needs_tdz = scanner.tracker.min_start(decl.atom) < decl.init_pos;
    }
    for decl in arena.declarators(decls) {
        let pattern = (decl.pat, decl.init);
        drop_needless_checks(arena, pattern, &scanner.tracker, out, eval_atom);
    }
}
