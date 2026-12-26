// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Single traversal over statements and expressions for scope and local analysis.

use rustc_hash::FxHashMap;
use smallvec::{SmallVec, smallvec};

use super::{BindingKind, NameList, pattern_names};
use crate::atom::Atom;
use crate::compiler::expr::{compound_binary, unwrap_paren};
use crate::compiler::local_facts::{Fact, Kind};
use crate::parser::ast::visit::{AstVisitor, walk_class, walk_function, walk_stmt};
use crate::parser::ast::*;

/// Receives what a walk over statements and expressions finds. Nested functions and classes are
/// walked like the code around them.
pub(crate) trait Visit {
    fn needs_expr(&self) -> bool {
        false
    }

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

pub(super) const SMALL_TRACKER: usize = 16;

fn push_expr_children(arena: &AstArena, id: ExprId, pending: &mut Pending) {
    match &arena.expr(id).kind {
        ExprKind::Array { elems } => {
            for elem in arena.array_elems(*elems).iter().rev() {
                if let ArrayElem::Expr(e) = elem {
                    pending.push(*e);
                }
            }
        }
        ExprKind::Template { parts } => push_template_children(arena, *parts, pending),
        ExprKind::TaggedTemplate { tag, parts } => {
            push_template_children(arena, *parts, pending);
            pending.push(*tag);
        }
        ExprKind::Conditional {
            test,
            consequent,
            alternate,
        } => {
            pending.push(*alternate);
            pending.push(*consequent);
            pending.push(*test);
        }
        ExprKind::Sequence { items } | ExprKind::ImportCall { args: items } => {
            for &item in arena.expr_items(*items).iter().rev() {
                pending.push(item);
            }
        }
        ExprKind::New { callee, args } => {
            for &arg in arena.expr_items(*args).iter().rev() {
                pending.push(arg);
            }
            pending.push(*callee);
        }
        ExprKind::Yield { arg, .. } => pending.push(*arg),
        _ => {}
    }
}

fn push_template_children(arena: &AstArena, parts: Range, pending: &mut Pending) {
    for part in arena.template_parts(parts).iter().rev() {
        if let TemplatePart::Expr(e) = part {
            pending.push(*e);
        }
    }
}

pub(super) struct BodyScanner<'a> {
    tracker: &'a mut dyn Visit,
    max_pos: u32,
    eval_atom: Atom,
    needs_expr: bool,
}

impl<'a> BodyScanner<'a> {
    pub(super) fn new(tracker: &'a mut dyn Visit, max_pos: u32, eval_atom: Atom) -> Self {
        let needs_expr = tracker.needs_expr();
        Self {
            tracker,
            max_pos,
            eval_atom,
            needs_expr,
        }
    }
}

impl AstVisitor for BodyScanner<'_> {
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
        while let Some(id) = pending.pop() {
            if id.is_none() {
                continue;
            }
            let node = arena.expr(id);
            if node.span.start >= self.max_pos {
                continue;
            }
            if self.needs_expr {
                self.tracker.expr(arena, id);
            }
            match &node.kind {
                ExprKind::Number(_)
                | ExprKind::BigInt(_)
                | ExprKind::String(_)
                | ExprKind::RegExp { .. }
                | ExprKind::Boolean(_)
                | ExprKind::Null
                | ExprKind::This
                | ExprKind::Super
                | ExprKind::PrivateName(_)
                | ExprKind::MetaProperty { .. }
                | ExprKind::ConstArray(_) => {}
                ExprKind::Identifier(atom) => {
                    self.tracker.identifier(*atom, node.span.start);
                }
                ExprKind::Member {
                    object, property, ..
                } => {
                    if let MemberProp::Expr(key) = property {
                        pending.push(*key);
                    }
                    pending.push(*object);
                }
                ExprKind::Binary { left, right, .. }
                | ExprKind::Logical { left, right, .. }
                | ExprKind::Assign {
                    target: left,
                    value: right,
                    ..
                } => {
                    pending.push(*right);
                    pending.push(*left);
                }
                ExprKind::Unary { arg, .. }
                | ExprKind::Update { arg, .. }
                | ExprKind::Paren { inner: arg }
                | ExprKind::Spread { arg }
                | ExprKind::Await { arg } => pending.push(*arg),
                ExprKind::Call { callee, args, .. } => {
                    let inner = unwrap_paren(arena, *callee);
                    let is_eval = matches!(
                        arena.expr(inner).kind,
                        ExprKind::Identifier(a) if a == self.eval_atom
                    );
                    if is_eval {
                        self.tracker.eval_call(node.span.start);
                    }
                    for &arg in arena.expr_items(*args).iter().rev() {
                        pending.push(arg);
                    }
                    pending.push(*callee);
                }
                ExprKind::Object { props } => self.object_props(arena, *props, &mut pending),
                ExprKind::Function(func) | ExprKind::Arrow(func) => {
                    self.visit_function(arena, *func);
                }
                ExprKind::Class(class) => self.visit_class(arena, *class),
                _ => push_expr_children(arena, id, &mut pending),
            }
        }
    }

    fn visit_function(&mut self, arena: &AstArena, id: FnId) {
        self.tracker.closure();
        let func = &arena.functions[id.0 as usize];
        if func.span.start >= self.max_pos {
            return;
        }
        if func.lazy.has(LazyBits::DYNAMIC) {
            walk_function(self, arena, id);
            return;
        }
        if func.lazy.has(LazyBits::NO_REFS) {
            if !func.lazy.has(LazyBits::PREPARSED) {
                walk_function(self, arena, id);
                return;
            }
            // A `NO_REFS` preparse skipped collecting free names, so treat the function as
            // potentially reading every tracked binding at its position.
            self.tracker.eval_call(func.span.start);
            return;
        }
        for &atom in arena.names(func.free_refs) {
            self.tracker.identifier(atom, func.span.start);
        }
    }

    fn visit_class(&mut self, arena: &AstArena, id: ClassId) {
        self.tracker.closure();
        walk_class(self, arena, id);
    }
}

impl BodyScanner<'_> {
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
pub(crate) fn visit_function(
    arena: &AstArena,
    id: FnId,
    eval_atom: Atom,
    visitor: &mut dyn Visit,
) {
    let mut scanner = BodyScanner::new(visitor, u32::MAX, eval_atom);
    walk_function(&mut scanner, arena, id);
}

pub(crate) fn visit_expr(
    arena: &AstArena,
    expr: ExprId,
    eval_atom: Atom,
    visitor: &mut dyn Visit,
) {
    let mut scanner = BodyScanner::new(visitor, u32::MAX, eval_atom);
    scanner.visit_expr(arena, expr);
}

pub(crate) fn visit_stmt(
    arena: &AstArena,
    stmt: StmtId,
    eval_atom: Atom,
    visitor: &mut dyn Visit,
) {
    let mut scanner = BodyScanner::new(visitor, u32::MAX, eval_atom);
    scanner.visit_stmt(arena, stmt);
}

/// Facts about the references and values of a function.
pub(crate) struct Facts {
    pub(crate) uses: Option<FxHashMap<Atom, u64>>,
    pub(crate) kinds: Option<FxHashMap<Atom, Fact>>,
    names: Option<Vec<Atom>>,
    closures: bool,
    pub(crate) collector: Option<Collector>,
    eval_atom: Atom,
    depth: u32,
}

pub(crate) struct Collector {
    pub(crate) facts: FxHashMap<Atom, Fact>,
    pub(crate) writes: Vec<(Atom, ExprId)>,
    pub(crate) unknown: SmallVec<[Atom; 4]>,
    pub(crate) has_with: bool,
}

impl Collector {
    fn new(arguments: Atom) -> Self {
        Self {
            facts: FxHashMap::default(),
            writes: Vec::new(),
            unknown: smallvec![arguments],
            has_with: false,
        }
    }

    fn unknown_pattern(&mut self, arena: &AstArena, pat: PatId) {
        let mut names = NameList::new();
        pattern_names(arena, pat, &mut names);
        for (atom, _) in names {
            self.facts.entry(atom).or_insert(Fact::VARIABLE);
            self.unknown.push(atom);
        }
    }
}

impl Facts {
    fn empty(eval_atom: Atom) -> Self {
        Self {
            uses: None,
            kinds: None,
            names: None,
            closures: false,
            collector: None,
            eval_atom,
            depth: 0,
        }
    }

    fn function(
        arena: &AstArena,
        id: FnId,
        eval_atom: Atom,
        arguments: Atom,
        tracked: Option<&[(Atom, BindingKind)]>,
    ) -> Self {
        let func = &arena.functions[id.0 as usize];
        let mut collector = Collector::new(arguments);
        for &param in arena.pat_items(func.params) {
            match arena.pat(param).kind {
                PatKind::Ident(atom) => {
                    collector.facts.insert(atom, Fact::PARAMETER);
                }
                _ => collector.unknown_pattern(arena, param),
            }
        }
        let mut facts = Self::empty(eval_atom);
        facts.uses = tracked.map(|variables| {
            variables
                .iter()
                .map(|&(atom, _)| (atom, 0))
                .collect::<FxHashMap<Atom, u64>>()
        });
        facts.collector = Some(collector);
        facts
    }
}

impl Visit for Facts {
    fn needs_expr(&self) -> bool {
        true
    }

    fn identifier(&mut self, atom: Atom, _start: u32) {
        let depth = self.depth.min(8);
        if let Some(uses) = &mut self.uses
            && let Some(weight) = uses.get_mut(&atom)
        {
            *weight += 1 << (3 * depth);
        }
        if let Some(names) = &mut self.names {
            names.push(atom);
        }
    }

    fn eval_call(&mut self, _start: u32) {
        self.closures = true;
    }

    fn expr(&mut self, arena: &AstArena, id: ExprId) {
        let eval_atom = self.eval_atom;
        let Some(collector) = &mut self.collector else {
            return;
        };
        let (target, value) = match arena.expr(id).kind {
            ExprKind::Assign { op, target, value } => match compound_binary(op) {
                Some(_) => (target, id),
                None => (target, value),
            },
            ExprKind::Update { arg, .. } => (arg, id),
            _ => return,
        };
        let target = unwrap_paren(arena, target);
        match arena.expr(target).kind {
            ExprKind::Identifier(atom) => collector.writes.push((atom, value)),
            ExprKind::Array { .. } | ExprKind::Object { .. } => {
                let names = names_in(arena, target, eval_atom);
                collector.unknown.extend(names);
            }
            _ => {}
        }
    }

    fn declarator(&mut self, arena: &AstArena, kind: VarKind, decl: &VarDeclarator) {
        let Some(collector) = &mut self.collector else {
            return;
        };
        let PatKind::Ident(atom) = arena.pat(decl.pat).kind else {
            collector.unknown_pattern(arena, decl.pat);
            return;
        };
        let fact = collector.facts.entry(atom).or_insert(Fact::VARIABLE);
        if !decl.init.is_none() {
            collector.writes.push((atom, decl.init));
        } else if kind != VarKind::Var {
            fact.kind = fact.kind.max(Kind::Plain);
        }
    }

    fn loop_head(&mut self, arena: &AstArena, head: &ForHead) {
        let eval_atom = self.eval_atom;
        let Some(collector) = &mut self.collector else {
            return;
        };
        match head {
            ForHead::Var(_, decls) => {
                for decl in arena.declarators(*decls) {
                    collector.unknown_pattern(arena, decl.pat);
                }
            }
            ForHead::Expr(target) => {
                let names = names_in(arena, *target, eval_atom);
                collector.unknown.extend(names);
            }
        }
    }

    fn catch_param(&mut self, arena: &AstArena, param: PatId) {
        if let Some(collector) = &mut self.collector {
            collector.unknown_pattern(arena, param);
        }
    }

    fn with_statement(&mut self) {
        if let Some(collector) = &mut self.collector {
            collector.has_with = true;
        }
    }

    fn closure(&mut self) {
        self.closures = true;
    }

    fn enter_loop(&mut self) {
        self.depth += 1;
    }

    fn leave_loop(&mut self) {
        self.depth -= 1;
    }
}

/// Walks function `id`, including its parameters, for its uses and local facts.
pub(crate) fn function_facts(
    arena: &AstArena,
    id: FnId,
    eval_atom: Atom,
    arguments: Atom,
    tracked: Option<&[(Atom, BindingKind)]>,
) -> Facts {
    let mut facts = Facts::function(arena, id, eval_atom, arguments, tracked);
    visit_function(arena, id, eval_atom, &mut facts);
    facts
}

/// Lists the identifiers that `expr` refers to, including inside nested functions.
pub(crate) fn names_in(arena: &AstArena, expr: ExprId, eval_atom: Atom) -> Vec<Atom> {
    let mut facts = Facts::empty(eval_atom);
    facts.names = Some(Vec::new());
    visit_expr(arena, expr, eval_atom, &mut facts);
    facts.names.unwrap_or_default()
}

/// Whether `expr` contains a function, class or direct eval call.
pub(crate) fn makes_closures(arena: &AstArena, expr: ExprId, eval_atom: Atom) -> bool {
    let mut facts = Facts::empty(eval_atom);
    visit_expr(arena, expr, eval_atom, &mut facts);
    facts.closures
}
