// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What is certain about the locals of a function without inner functions and `eval`. Nothing
//! else can reach them, so its own source shows every value they can hold.

use alloc::rc::Rc;
use alloc::vec::Vec;

use crate::collections::FxHashMap;
use smallvec::SmallVec;

use crate::atom::Atom;
use crate::cold_sort::cold_sort_indices;
use crate::compiler::emit::Compiler;
use crate::compiler::expr::{compound_binary, unwrap_paren};
use crate::compiler::scope::BindingKind;
use super::walk::{self as analysis, Facts};
use crate::parser::PError as JsError;
use crate::parser::ast::*;
use crate::tuning;

/// Passes over the assignments of a function before the analysis gives up. Values rarely go
/// through more than two or three variables.
const MAX_PASSES: usize = 16;
const MAX_DEPTH: u32 = 64;

/// The values an expression can have. Each kind includes the ones before it, so the larger of
/// two describes a value that can come from either.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum Kind {
    Int,
    Number,
    /// Also strings, booleans, `null` and `undefined`. Turning any of these into a number runs no
    /// code of the page and cannot fail.
    Plain,
    /// Also BigInts and symbols, which do not mix with numbers.
    /// They still have a property key that needs no code to run.
    Primitive,
    Any,
}

#[derive(Clone, Copy)]
pub(crate) struct Fact {
    pub(crate) kind: Kind,
    /// What the variable holds when the function starts.
    /// It counts for every read in front of `ready`.
    pub(crate) entry: Kind,
    pub(crate) ready: u32,
}

impl Fact {
    pub(crate) const VARIABLE: Self = Self {
        kind: Kind::Int,
        entry: Kind::Plain,
        ready: u32::MAX,
    };
    pub(crate) const PARAMETER: Self = Self {
        entry: Kind::Any,
        ..Self::VARIABLE
    };

    fn at(&self, position: u32) -> Kind {
        if position >= self.ready {
            return self.kind;
        }
        self.kind.max(self.entry)
    }
}

/// `owner` is set for a function whose locals are private to it. The rest is only computed for
/// functions that ask, because most never do arithmetic on integers.
#[derive(Default)]
pub(crate) struct LocalFacts {
    owner: Option<FnId>,
    pub(crate) open_handlers: u32,
    /// Set when `owner` is `None` only because the function encloses inner functions or classes.
    /// Checked lazily to tell uncaptured locals apart from captured ones.
    enclosing: Option<FnId>,
    /// Lazily collected names read by inner functions or classes (`Some(None)` means opaque).
    /// Any local absent from `Some(Some(names))` cannot be mutated by an arbitrary call.
    inner_refs: Option<Option<SmallVec<[Atom; 8]>>>,
}

impl Compiler<'_> {
    /// Notes whether only the statements of function `id` can reach its locals. `shared` is true
    /// when an `arguments` object is connected to the parameters.
    pub(crate) fn note_private_locals(&mut self, id: FnId, shared: bool) {
        if !tuning::INTEGER_FACTS {
            return;
        }
        let arena = self.arena;
        let func = &arena.functions[id.0 as usize];
        let inside = |span: crate::error::Span| func.span.contains(span);
        // The parser finishes inner functions and classes first, so the arena has them in front,
        // ordered by where they end.
        let last =
            id.0.checked_sub(1)
                .and_then(|i| arena.functions.get(i as usize));
        let class = arena
            .classes
            .partition_point(|class| class.span.end <= func.span.start);
        let encloses = last.is_some_and(|inner| inside(inner.span))
            || arena
                .classes
                .get(class)
                .is_some_and(|class| inside(class.span));
        if !shared && !func.has_direct_eval {
            if !encloses {
                self.ctx_mut().locals.owner = Some(id);
            } else {
                self.ctx_mut().locals.enclosing = Some(id);
            }
        }
    }

    pub(crate) fn locals_are_private(&self) -> bool {
        self.ctx().locals.owner.is_some()
    }

    /// Whether `atom` cannot be reached by any closure, class initializer, `eval`, or mapped
    /// `arguments` of the current function. Computed lazily on the first query when needed.
    pub(crate) fn local_is_private(&mut self, atom: Atom) -> bool {
        if self.ctx().locals.owner.is_some() {
            return true;
        }
        let Some(id) = self.ctx().locals.enclosing else {
            return false;
        };
        if self.local_binding(atom).is_some_and(|b| b.captured) {
            return false;
        }
        if self.ctx().locals.inner_refs.is_none() {
            let refs = collect_inner_refs(self.arena, id);
            self.ctx_mut().locals.inner_refs = Some(refs);
        }
        self.ctx()
            .locals
            .inner_refs
            .as_ref()
            .and_then(|refs| refs.as_ref())
            .is_some_and(|refs| !refs.contains(&atom))
    }

    /// Whether a handler of this function can still see its locals after an exception.
    /// It also counts the handler itself, which an outer one may surround.
    pub(crate) fn in_try_statement(&self) -> bool {
        self.ctx().locals.open_handlers > 0
    }

    /// Returns the cached facts of function `id`, walking it when needed.
    pub(crate) fn facts_for(&mut self, id: FnId) -> Rc<Facts> {
        if let Some(facts) = self.facts.get(&id) {
            return Rc::clone(facts);
        }
        let facts = Rc::new(self.build_facts(id));
        self.facts.insert(id, Rc::clone(&facts));
        facts
    }

    fn build_facts(&self, id: FnId) -> Facts {
        let arena = self.arena;
        let mut facts =
            analysis::function_facts(arena, id, self.atom_eval, self.atom_arguments, None);
        if let Some(collector) = facts.collector.take() {
            let kinds = if collector.has_with {
                FxHashMap::default()
            } else {
                let mut table = collector.facts;
                for atom in &collector.unknown {
                    if let Some(fact) = table.get_mut(atom) {
                        fact.kind = Kind::Any;
                    }
                }
                let func = &arena.functions[id.0 as usize];
                if let FunctionBody::Stmts { stmts, .. } = func.body(arena) {
                    mark_ready(arena, stmts, &mut table);
                }
                settle(arena, table, &collector.writes)
            };
            facts.kinds = Some(kinds);
        }
        facts
    }

    /// Returns the smallest kind that is certain for the value of `expr`.
    /// Variables only have one in a function that keeps them private.
    pub(crate) fn expr_kind(&mut self, expr: ExprId) -> Kind {
        let arena = self.arena;
        let kind = kind_of(arena, expr, &Read::Any, 0);
        let Some(owner) = self.ctx().locals.owner else {
            return kind;
        };
        if kind == Kind::Int {
            return kind;
        }
        // Looking at the whole function is not worth it for a value that no variable changes, such
        // as the result of a call.
        if !self.facts.contains_key(&owner) && kind_of(arena, expr, &Read::Int, 0) == kind {
            return kind;
        }
        let facts = self.facts_for(owner);
        let read = match facts.kinds.as_ref() {
            Some(kinds) => Read::Facts(kinds, Some(self)),
            None => Read::Any,
        };
        kind_of(arena, expr, &read, 0)
    }

    /// Whether evaluating `expr` runs no code of the page and cannot throw, so that nothing can
    /// tell when it happens.
    pub(crate) fn is_pure(&mut self, expr: ExprId) -> Result<bool, JsError> {
        self.is_pure_at(expr, 0)
    }

    fn is_pure_at(&mut self, expr: ExprId, depth: u32) -> Result<bool, JsError> {
        if depth > MAX_DEPTH {
            return Ok(false);
        }
        let expr = unwrap_paren(self.arena, expr);
        let (first, second, limit) = match self.arena.expr(expr).kind {
            ExprKind::Unary { op, arg } => match op {
                UnaryOp::Not | UnaryOp::Void | UnaryOp::Typeof => (arg, arg, Kind::Any),
                UnaryOp::Minus | UnaryOp::Plus | UnaryOp::BitNot => (arg, arg, Kind::Plain),
                UnaryOp::Delete => return Ok(false),
            },
            ExprKind::Binary { op, left, right } => match op {
                BinaryOp::In | BinaryOp::Instanceof => return Ok(false),
                BinaryOp::StrictEq | BinaryOp::StrictNeq => (left, right, Kind::Any),
                // Joining two strings can exceed their length limit.
                BinaryOp::Add => (left, right, Kind::Number),
                _ => (left, right, Kind::Plain),
            },
            ExprKind::Logical { left, right, .. } => (left, right, Kind::Any),
            ExprKind::Conditional {
                test,
                consequent,
                alternate,
            } => {
                return Ok(self.is_pure_at(test, depth + 1)?
                    && self.is_pure_at(consequent, depth + 1)?
                    && self.is_pure_at(alternate, depth + 1)?);
            }
            ExprKind::Array { elems } => {
                for elem in self.arena.array_elems(elems) {
                    if let ArrayElem::Expr(id) = *elem
                        && (matches!(self.arena.expr(id).kind, ExprKind::Spread { .. })
                            || !self.is_pure_at(id, depth + 1)?)
                    {
                        return Ok(false);
                    }
                }
                return Ok(true);
            }
            ExprKind::Object { props } => {
                for &prop_id in self.arena.prop_items(props) {
                    match self.arena.props[prop_id.0 as usize] {
                        PropAst::Init { key, value, .. } => {
                            let bad_key = match key {
                                PropKey::Computed(_) | PropKey::Private(_) => true,
                                PropKey::Ident(atom) => {
                                    self.atoms.resolve(atom) == Some("__proto__")
                                }
                                PropKey::String(s) => {
                                    matches!(self.strings.slice(s), PoolStr::Ascii(b"__proto__"))
                                }
                                PropKey::Number(_) => false,
                            };
                            if bad_key || !self.is_pure_at(value, depth + 1)? {
                                return Ok(false);
                            }
                        }
                        PropAst::Method { key, .. } => {
                            if matches!(key, PropKey::Computed(_) | PropKey::Private(_)) {
                                return Ok(false);
                            }
                        }
                        _ => return Ok(false),
                    }
                }
                return Ok(true);
            }
            _ => return self.is_inert(expr),
        };
        for part in [first, second] {
            if limit != Kind::Any && self.expr_kind(part) > limit {
                return Ok(false);
            }
            if !self.is_pure_at(part, depth + 1)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether `expr` is pure and no other function can change its value. Then it may be evaluated
    /// before a conversion that comes first in the source, even if that runs a `valueOf`.
    pub(crate) fn is_settled(&mut self, expr: ExprId) -> Result<bool, JsError> {
        if self.const_expr_value(expr).is_some() {
            return Ok(true);
        }
        if !self.is_pure(expr)? {
            return Ok(false);
        }
        let names = analysis::names_in(self.arena, expr, self.atom_eval);
        let private = self.locals_are_private();
        Ok(names.iter().all(|&name| {
            private
                && self
                    .local_binding(name)
                    .is_some_and(|binding| !binding.global)
        }))
    }

    /// Counts how often each tracked variable runs, with loops counting for more.
    pub(crate) fn use_weights(
        &self,
        id: FnId,
        variables: &[(Atom, BindingKind)],
    ) -> FxHashMap<Atom, u64> {
        // Only these names count, because the function can contain a whole library.
        // A weight for each name in there would take longer than compiling it.
        analysis::function_facts(
            self.arena,
            id,
            self.atom_eval,
            self.atom_arguments,
            Some(variables),
        )
        .uses
        .unwrap_or_default()
    }

    /// Moves the variables that run most often to the front. The first ones get the registers
    /// that every instruction can name, and the others need a copy for each use.
    pub(crate) fn order_by_use(&self, id: FnId, variables: &mut [(Atom, BindingKind)]) {
        let weights_map = self.use_weights(id, variables);
        let weights: Vec<u64> = variables
            .iter()
            .map(|&(atom, _)| weights_map.get(&atom).copied().unwrap_or(0))
            .collect();
        let mut order: Vec<usize> = (0..variables.len()).collect();
        cold_sort_indices(&mut order, &mut |left, right| {
            weights[right]
                .cmp(&weights[left])
                .then_with(|| left.cmp(&right))
        });
        let ordered: Vec<_> = order.iter().map(|&index| variables[index]).collect();
        for (slot, variable) in variables.iter_mut().zip(ordered) {
            *slot = variable;
        }
    }

    pub(crate) fn makes_closures(&self, expr: ExprId) -> bool {
        analysis::makes_closures(self.arena, expr, self.atom_eval)
    }
}

/// Where `kind_of` reads the kind of a variable. An enum keeps one copy of the recursive walk.
enum Read<'a, 'b> {
    Any,
    Int,
    Facts(&'a FxHashMap<Atom, Fact>, Option<&'a Compiler<'b>>),
}

impl Read<'_, '_> {
    fn get(&self, atom: Atom, at: u32) -> Kind {
        let (facts, filter) = match self {
            Self::Any => return Kind::Any,
            Self::Int => return Kind::Int,
            Self::Facts(facts, filter) => (*facts, *filter),
        };
        let Some(fact) = facts.get(&atom) else {
            return Kind::Any;
        };
        if let Some(compiler) = filter {
            let variable = compiler.local_binding(atom).is_some_and(|binding| {
                matches!(
                    binding.kind,
                    BindingKind::Var | BindingKind::Let | BindingKind::Const | BindingKind::Param
                ) && !binding.global
            });
            if !variable {
                return Kind::Any;
            }
        }
        fact.at(at)
    }
}

/// Starts from the smallest kind and raises it until every assignment agrees. Stopping earlier
/// would leave kinds that are too small, so then none is kept.
fn settle(
    arena: &AstArena,
    mut facts: FxHashMap<Atom, Fact>,
    writes: &[(Atom, ExprId)],
) -> FxHashMap<Atom, Fact> {
    for _ in 0..MAX_PASSES {
        let mut changed = false;
        for &(atom, value) in writes {
            let Some(old) = facts.get(&atom).map(|fact| fact.kind) else {
                continue;
            };
            if old == Kind::Any {
                continue;
            }
            let kind = old.max(kind_of(arena, value, &Read::Facts(&facts, None), 0));
            if let Some(fact) = facts.get_mut(&atom).filter(|_| kind != old) {
                fact.kind = kind;
                changed = true;
            }
        }
        if !changed {
            return facts;
        }
    }
    FxHashMap::default()
}

/// Finds the first assignment of each variable that runs before everything behind it. Only the
/// statements at the top of a function are sure to run in the order of the source.
fn mark_ready(arena: &AstArena, stmts: &[StmtId], facts: &mut FxHashMap<Atom, Fact>) {
    for &stmt in stmts {
        match &arena.stmt(stmt).kind {
            StmtKind::VarDecl { decls, .. }
            | StmtKind::For {
                init: ForInit::Var(VarKind::Var, decls),
                ..
            } => mark_decls(arena, *decls, facts),
            StmtKind::Expr { expr }
            | StmtKind::For {
                init: ForInit::Expr(expr),
                ..
            } => mark_assigned(arena, *expr, facts),
            _ => {}
        }
    }
}

fn mark_decls(arena: &AstArena, decls: Range, facts: &mut FxHashMap<Atom, Fact>) {
    for decl in arena.declarators(decls) {
        mark_assigned(arena, decl.init, facts);
        if let PatKind::Ident(atom) = arena.pat(decl.pat).kind {
            mark_from(arena, atom, decl.init, facts);
        }
    }
}

fn mark_from(arena: &AstArena, atom: Atom, value: ExprId, facts: &mut FxHashMap<Atom, Fact>) {
    if value.is_none() {
        return;
    }
    if let Some(fact) = facts.get_mut(&atom) {
        fact.ready = fact.ready.min(arena.expr(value).span.end);
    }
}

fn mark_assigned(arena: &AstArena, expr: ExprId, facts: &mut FxHashMap<Atom, Fact>) {
    if expr.is_none() {
        return;
    }
    let expr = unwrap_paren(arena, expr);
    let items = match &arena.expr(expr).kind {
        ExprKind::Sequence { items } => arena.expr_items(*items),
        _ => core::slice::from_ref(&expr),
    };
    for &item in items {
        let mut item = unwrap_paren(arena, item);
        while let ExprKind::Assign {
            op: AssignOp::Assign,
            target,
            value,
        } = arena.expr(item).kind
        {
            if let ExprKind::Identifier(atom) = arena.expr(unwrap_paren(arena, target)).kind {
                mark_from(arena, atom, value, facts);
            }
            item = unwrap_paren(arena, value);
        }
    }
}

fn numeric(operand: Kind) -> Kind {
    if operand <= Kind::Plain {
        Kind::Number
    } else {
        Kind::Primitive
    }
}

/// A number and a BigInt do not mix, so one operand that is no BigInt makes the result a number
/// or an exception.
fn binary_kind(op: BinaryOp, left: Kind, right: Kind) -> Kind {
    let low = left.min(right);
    match op {
        BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor | BinaryOp::Shl | BinaryOp::Shr => {
            if low <= Kind::Plain {
                Kind::Int
            } else {
                Kind::Primitive
            }
        }
        BinaryOp::Ushr => Kind::Number,
        BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Mod | BinaryOp::Exp => {
            numeric(low)
        }
        BinaryOp::Add if left.max(right) <= Kind::Number => Kind::Number,
        BinaryOp::Add if low <= Kind::Plain => Kind::Plain,
        BinaryOp::Add => Kind::Primitive,
        _ => Kind::Plain,
    }
}

fn collect_inner_refs(arena: &AstArena, id: FnId) -> Option<SmallVec<[Atom; 8]>> {
    let func = &arena.functions[id.0 as usize];
    let mut refs: SmallVec<[Atom; 8]> = SmallVec::new();
    for inner in arena.functions[..id.0 as usize].iter().rev() {
        if inner.span.end <= func.span.start {
            break;
        }
        if inner.span.start < func.span.start
            || inner.has_direct_eval
            || inner.lazy.has(LazyBits::DYNAMIC)
            || inner.lazy.has(LazyBits::NO_REFS)
        {
            return None;
        }
        for &atom in arena.names(inner.free_refs) {
            if refs.contains(&atom) {
                continue;
            }
            if refs.len() >= 32 {
                return None;
            }
            refs.push(atom);
        }
    }
    let class_start = arena
        .classes
        .partition_point(|class| class.span.end <= func.span.start);
    for class in &arena.classes[class_start..] {
        if class.span.end > func.span.end {
            break;
        }
        if class.span.start < func.span.start {
            continue;
        }
        let has_init = arena.class_elems(class.elems).iter().any(|elem| {
            matches!(elem, ClassElementAst::Field { value, .. } if !value.is_none())
                || matches!(elem, ClassElementAst::StaticBlock { .. })
        });
        if has_init {
            return None;
        }
    }
    Some(refs)
}

#[optimize(size)]
fn kind_of(arena: &AstArena, expr: ExprId, read: &Read<'_, '_>, depth: u32) -> Kind {
    if expr.is_none() || depth > MAX_DEPTH {
        return Kind::Any;
    }
    let kind = |expr: ExprId| kind_of(arena, expr, read, depth + 1);
    let node = arena.expr(expr);
    match &node.kind {
        ExprKind::Number(number) => {
            let int = f64::from(*number as i32) == *number;
            if int && (*number != 0.0 || number.is_sign_positive()) {
                Kind::Int
            } else {
                Kind::Number
            }
        }
        ExprKind::String(_) | ExprKind::Boolean(_) | ExprKind::Null | ExprKind::Template { .. } => {
            Kind::Plain
        }
        ExprKind::BigInt(_) => Kind::Primitive,
        ExprKind::Identifier(atom) => read.get(*atom, node.span.start),
        ExprKind::Paren { inner } => kind(*inner),
        ExprKind::Unary { op, arg } => match op {
            UnaryOp::Plus => Kind::Number,
            UnaryOp::Minus => numeric(kind(*arg)),
            UnaryOp::BitNot => binary_kind(BinaryOp::BitXor, kind(*arg), Kind::Any),
            UnaryOp::Not | UnaryOp::Typeof | UnaryOp::Void | UnaryOp::Delete => Kind::Plain,
        },
        ExprKind::Update { arg, .. } => numeric(kind(*arg)),
        ExprKind::Binary { op, left, right } => binary_kind(*op, kind(*left), kind(*right)),
        ExprKind::Logical { left, right, .. } => kind(*left).max(kind(*right)),
        ExprKind::Conditional {
            consequent,
            alternate,
            ..
        } => kind(*consequent).max(kind(*alternate)),
        ExprKind::Sequence { items } => arena
            .expr_items(*items)
            .last()
            .map_or(Kind::Any, |&last| kind(last)),
        ExprKind::Assign { op, target, value } => match (compound_binary(*op), op) {
            (Some(op), _) => binary_kind(op, kind(*target), kind(*value)),
            (None, AssignOp::Assign) => kind(*value),
            _ => kind(*target).max(kind(*value)),
        },
        _ => Kind::Any,
    }
}
