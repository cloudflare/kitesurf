// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What is certain about the locals of a function without `eval`. Only its own statements and the
//! functions inside it can reach them, so its source shows every value they can hold.

use core::cmp::Reverse;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::atom::Atom;
use crate::compiler::emit::Compiler;
use crate::compiler::expr::{compound_binary, unwrap_paren};
use crate::compiler::late_locals::LateLocal;
use crate::compiler::scope::{BindingKind, NameList, Visit, pattern_names, visit_expr, visit_function};
use crate::error::Span;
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
struct Fact {
    kind: Kind,
    /// What the variable holds when the function starts.
    /// It counts for every read in front of `ready`.
    entry: Kind,
    ready: u32,
}

impl Fact {
    const VARIABLE: Self = Self {
        kind: Kind::Int,
        entry: Kind::Plain,
        ready: u32::MAX,
    };
    const PARAMETER: Self = Self {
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

/// `owner` is set when only the statements of a function, and of functions inside it, can reach
/// its locals. The rest is computed on demand, because most functions never ask.
#[derive(Default)]
pub(crate) struct LocalFacts {
    owner: Option<FnId>,
    inside: Inside,
    others: Option<Others>,
    kinds: Option<FxHashMap<Atom, Fact>>,
    pub(super) open_handlers: u32,
    pub(super) late: Vec<LateLocal>,
}

/// What a function contains that can run while its own statements wait.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Inside {
    #[default]
    Nothing,
    Functions,
    /// The parser lists the names that a function uses, but not those of a class body.
    Classes,
}

/// The functions around a whole program run once. Walking through all of it to save a few
/// copies there would cost more than it gains.
const MAX_SPAN: u32 = 64 * 1024;

/// The names that inner functions use, by whether they also assign them.
#[derive(Default)]
struct Others {
    seen: FxHashSet<Atom>,
    /// `None` if it is not known yet, and an empty option if all names count.
    assigned: Option<Option<FxHashSet<Atom>>>,
}

impl Compiler<'_> {
    /// Notes who can reach the locals of function `id`. `shared` is true when an `arguments`
    /// object is connected to the parameters.
    pub(crate) fn note_private_locals(&mut self, id: FnId, shared: bool) {
        if !tuning::INTEGER_FACTS {
            return;
        }
        let arena = self.arena;
        let func = &arena.functions[id.0 as usize];
        if shared || func.has_direct_eval || inner_functions(arena, id).any(|f| f.has_direct_eval) {
            return;
        }
        let class = arena
            .classes
            .partition_point(|class| class.span.end <= func.span.start);
        let class = arena.classes.get(class);
        let inside = if class.is_some_and(|class| encloses(func.span, class.span)) {
            Inside::Classes
        } else if inner_functions(arena, id).next().is_some() {
            Inside::Functions
        } else {
            Inside::Nothing
        };
        let locals = &mut self.ctx_mut().locals;
        (locals.owner, locals.inside) = (Some(id), inside);
    }

    /// Whether the function contains no other function that could reach its locals.
    pub(crate) fn locals_are_private(&self) -> bool {
        let locals = &self.ctx().locals;
        locals.owner.is_some() && locals.inside == Inside::Nothing
    }

    pub(super) fn knows_other_users(&self) -> bool {
        self.ctx().locals.owner.is_some()
    }

    /// Whether anything but the statements of this function can read or assign the local `name`.
    /// If not, it can change early or late without anyone noticing.
    pub(crate) fn others_see(&mut self, name: Atom) -> bool {
        let locals = &self.ctx().locals;
        match (locals.owner, locals.inside) {
            (Some(_), Inside::Nothing) => false,
            (Some(id), Inside::Functions) => self.others(id).seen.contains(&name),
            _ => true,
        }
    }

    /// Whether anything but the statements of this function can assign the local `name`. If not, no
    /// call and no getter changes it.
    pub(crate) fn others_assign(&mut self, name: Atom) -> bool {
        let (owner, inside) = (self.ctx().locals.owner, self.ctx().locals.inside);
        let Some(id) = owner else {
            return true;
        };
        match inside {
            Inside::Nothing => return false,
            Inside::Functions if !self.others(id).seen.contains(&name) => return false,
            _ => {}
        }
        match self.assigned_by_others(id) {
            Some(names) => names.contains(&name),
            None => true,
        }
    }

    fn others(&mut self, id: FnId) -> &mut Others {
        let arena = self.arena;
        let others = &mut self.ctx_mut().locals.others;
        others.get_or_insert_with(|| {
            let mut found = Others::default();
            let mut start = u32::MAX;
            // The names of a function include those of the functions inside it.
            for inner in inner_functions(arena, id) {
                if inner.span.start < start {
                    start = inner.span.start;
                    found.seen.extend(inner.lazy_refs.iter().copied());
                }
            }
            found
        })
    }

    /// Returns `None` when every name has to count as assigned.
    fn assigned_by_others(&mut self, id: FnId) -> Option<&FxHashSet<Atom>> {
        let (arena, eval_atom) = (self.arena, self.atom_eval);
        let span = arena.functions[id.0 as usize].span;
        let assigned = self.others(id).assigned.get_or_insert_with(|| {
            if span.end - span.start > MAX_SPAN {
                return None;
            }
            let found = visit_function(arena, id, eval_atom, OthersAssign::new(eval_atom));
            (!found.uses_eval).then(|| found.names.into_iter().collect())
        });
        assigned.as_ref()
    }

    /// Whether a handler of this function can still see its locals after an exception.
    /// It also counts the handler itself, which an outer one may surround.
    pub(crate) fn in_try_statement(&self) -> bool {
        self.ctx().locals.open_handlers > 0
    }

    /// Returns the smallest kind that is certain for the value of `expr`.
    /// Variables only have one if no inner function assigns them.
    pub(crate) fn expr_kind(&mut self, expr: ExprId) -> Kind {
        let arena = self.arena;
        let kind = kind_of(arena, expr, &|_, _| Kind::Any, 0);
        let Some(owner) = self.ctx().locals.owner.filter(|_| kind != Kind::Int) else {
            return kind;
        };
        if self.ctx().locals.kinds.is_none() {
            let kinds = self.collect_kinds(owner);
            self.ctx_mut().locals.kinds = Some(kinds);
        }
        kind_of(arena, expr, &|atom, at| self.local_kind(atom, at), 0)
    }

    fn collect_kinds(&mut self, owner: FnId) -> FxHashMap<Atom, Fact> {
        let arena = self.arena;
        let mut unknown = vec![self.atom_arguments];
        if self.ctx().locals.inside != Inside::Nothing {
            let Some(names) = self.assigned_by_others(owner) else {
                return FxHashMap::default();
            };
            unknown.extend(names.iter().copied());
            // A function in a block can also become the value of a variable outside of it.
            unknown.extend(inner_functions(arena, owner).filter_map(|inner| inner.name));
        }
        collect(arena, owner, self.atom_eval, unknown)
    }

    fn local_kind(&self, atom: Atom, at: u32) -> Kind {
        let known = self.ctx().locals.kinds.as_ref();
        let Some(fact) = known.and_then(|kinds| kinds.get(&atom)) else {
            return Kind::Any;
        };
        let variable = self.local_binding(atom).is_some_and(|binding| {
            matches!(
                binding.kind,
                BindingKind::Var | BindingKind::Let | BindingKind::Const | BindingKind::Param
            ) && !binding.global
        });
        if variable { fact.at(at) } else { Kind::Any }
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
                UnaryOp::Not | UnaryOp::Void => (arg, arg, Kind::Any),
                UnaryOp::Minus | UnaryOp::Plus | UnaryOp::BitNot => (arg, arg, Kind::Plain),
                UnaryOp::Delete | UnaryOp::Typeof => return Ok(false),
            },
            ExprKind::Binary { op, left, right } => match op {
                BinaryOp::In | BinaryOp::Instanceof => return Ok(false),
                BinaryOp::StrictEq | BinaryOp::StrictNeq => (left, right, Kind::Any),
                // Joining two strings can exceed their length limit.
                BinaryOp::Add => (left, right, Kind::Number),
                _ => (left, right, Kind::Plain),
            },
            ExprKind::Logical { left, right, .. } => (left, right, Kind::Any),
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
        let mut names = Vec::new();
        visit_expr(self.arena, expr, self.atom_eval, Names(&mut names));
        Ok(names.into_iter().all(|name| {
            let binding = self.local_binding(name);
            binding.is_some_and(|binding| !binding.global) && !self.others_assign(name)
        }))
    }

    /// Moves the variables that run most often to the front. The first ones get the registers
    /// that every instruction can name, and the others need a copy for each use.
    pub(crate) fn order_by_use(&self, id: FnId, variables: &mut [(Atom, BindingKind)]) {
        let uses = visit_function(self.arena, id, self.atom_eval, Uses::default());
        let count = |atom: &Atom| uses.weights.get(atom).copied().unwrap_or(0);
        variables.sort_by_key(|(atom, _)| Reverse(count(atom)));
    }

    pub(crate) fn makes_closures(&self, expr: ExprId) -> bool {
        visit_expr(self.arena, expr, self.atom_eval, Closures(false)).0
    }
}

#[derive(Default)]
struct Uses {
    weights: FxHashMap<Atom, u64>,
    depth: u32,
}

impl Visit for Uses {
    fn identifier(&mut self, atom: Atom, _: u32) {
        *self.weights.entry(atom).or_default() += 1 << (3 * self.depth.min(8));
    }

    fn enter_loop(&mut self) {
        self.depth += 1;
    }

    fn leave_loop(&mut self) {
        self.depth -= 1;
    }
}

struct Closures(bool);

impl Visit for Closures {
    fn closure(&mut self) {
        self.0 = true;
    }

    fn eval_call(&mut self, _: u32) {
        self.0 = true;
    }
}

struct Names<'a>(&'a mut Vec<Atom>);

impl Visit for Names<'_> {
    fn identifier(&mut self, atom: Atom, _: u32) {
        self.0.push(atom);
    }
}

fn encloses(outer: Span, inner: Span) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}

/// All functions inside of `id`, the last one first. The parser finishes them before the function
/// itself, so they stand right in front of it, ordered by where they end.
fn inner_functions(arena: &AstArena, id: FnId) -> impl Iterator<Item = &FunctionAst> {
    let outer = arena.functions[id.0 as usize].span;
    let before = arena.functions[..id.0 as usize].iter().rev();
    before.take_while(move |inner| encloses(outer, inner.span))
}

/// Collects what inner functions and classes assign. Names of their own can be among it, which
/// only means that a local of the same name is not trusted either.
struct OthersAssign {
    names: Vec<Atom>,
    depth: u32,
    uses_eval: bool,
    eval_atom: Atom,
}

impl OthersAssign {
    fn new(eval_atom: Atom) -> Self {
        Self {
            names: Vec::new(),
            depth: 0,
            uses_eval: false,
            eval_atom,
        }
    }
}

impl Visit for OthersAssign {
    fn eval_call(&mut self, _: u32) {
        self.uses_eval = true;
    }

    fn closure(&mut self) {
        self.depth += 1;
    }

    fn closure_end(&mut self) {
        self.depth -= 1;
    }

    fn loop_head(&mut self, arena: &AstArena, head: &ForHead) {
        if self.depth > 0
            && let ForHead::Expr(target) = head
        {
            visit_expr(arena, *target, self.eval_atom, Names(&mut self.names));
        }
    }

    fn expr(&mut self, arena: &AstArena, id: ExprId) {
        let target = match arena.expr(id).kind {
            ExprKind::Assign { target, .. } | ExprKind::Update { arg: target, .. } => target,
            _ => return,
        };
        let member = matches!(
            arena.expr(unwrap_paren(arena, target)).kind,
            ExprKind::Member { .. }
        );
        if self.depth > 0 && !member {
            visit_expr(arena, target, self.eval_atom, Names(&mut self.names));
        }
    }
}

struct Collector {
    facts: FxHashMap<Atom, Fact>,
    /// Each assignment with the expression that has the assigned value. For `x += 1` and `x++`
    /// that is the assignment itself.
    writes: Vec<(Atom, ExprId)>,
    unknown: Vec<Atom>,
    has_with: bool,
    eval_atom: Atom,
}

impl Collector {
    fn unknown_pattern(&mut self, arena: &AstArena, pat: PatId) {
        let mut names = NameList::new();
        pattern_names(arena, pat, &mut names);
        for (atom, _) in names {
            self.facts.entry(atom).or_insert(Fact::VARIABLE);
            self.unknown.push(atom);
        }
    }

    fn unknown_targets(&mut self, arena: &AstArena, target: ExprId) {
        visit_expr(arena, target, self.eval_atom, Names(&mut self.unknown));
    }
}

impl Visit for Collector {
    fn declarator(&mut self, arena: &AstArena, kind: VarKind, decl: &VarDeclarator) {
        let PatKind::Ident(atom) = arena.pat(decl.pat).kind else {
            return self.unknown_pattern(arena, decl.pat);
        };
        let fact = self.facts.entry(atom).or_insert(Fact::VARIABLE);
        if !decl.init.is_none() {
            self.writes.push((atom, decl.init));
        } else if kind != VarKind::Var {
            fact.kind = fact.kind.max(Kind::Plain);
        }
    }

    fn loop_head(&mut self, arena: &AstArena, head: &ForHead) {
        match head {
            ForHead::Var(_, decls) => {
                for decl in arena.declarators(*decls) {
                    self.unknown_pattern(arena, decl.pat);
                }
            }
            ForHead::Expr(target) => self.unknown_targets(arena, *target),
        }
    }

    fn catch_param(&mut self, arena: &AstArena, param: PatId) {
        self.unknown_pattern(arena, param);
    }

    fn with_statement(&mut self) {
        self.has_with = true;
    }

    fn expr(&mut self, arena: &AstArena, id: ExprId) {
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
            ExprKind::Identifier(atom) => self.writes.push((atom, value)),
            ExprKind::Array { .. } | ExprKind::Object { .. } => self.unknown_targets(arena, target),
            _ => {}
        }
    }
}

fn collect(
    arena: &AstArena,
    id: FnId,
    eval_atom: Atom,
    unknown: Vec<Atom>,
) -> FxHashMap<Atom, Fact> {
    let func = &arena.functions[id.0 as usize];
    let mut found = Collector {
        facts: FxHashMap::default(),
        writes: Vec::new(),
        unknown,
        has_with: false,
        eval_atom,
    };
    for &param in arena.pat_items(func.params) {
        match arena.pat(param).kind {
            PatKind::Ident(atom) => {
                found.facts.insert(atom, Fact::PARAMETER);
            }
            _ => found.unknown_pattern(arena, param),
        }
    }
    let mut found = visit_function(arena, id, eval_atom, found);
    // Inside `with`, a name can belong to the object instead.
    if found.has_with {
        return FxHashMap::default();
    }
    for atom in &found.unknown {
        if let Some(fact) = found.facts.get_mut(atom) {
            fact.kind = Kind::Any;
        }
    }
    mark_ready(arena, arena.stmt_items(func.body), &mut found.facts);
    settle(arena, found.facts, &found.writes)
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
            let read = |atom: Atom, at: u32| facts.get(&atom).map_or(Kind::Any, |fact| fact.at(at));
            let kind = old.max(kind_of(arena, value, &read, 0));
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
            } => {
                for decl in arena.declarators(*decls) {
                    mark_assigned(arena, decl.init, facts);
                    if let PatKind::Ident(atom) = arena.pat(decl.pat).kind {
                        mark_from(arena, atom, decl.init, facts);
                    }
                }
            }
            StmtKind::Expr { expr }
            | StmtKind::For {
                init: ForInit::Expr(expr),
                ..
            } => mark_assigned(arena, *expr, facts),
            _ => {}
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

fn kind_of(arena: &AstArena, expr: ExprId, read: &impl Fn(Atom, u32) -> Kind, depth: u32) -> Kind {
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
        ExprKind::Identifier(atom) => read(*atom, node.span.start),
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
