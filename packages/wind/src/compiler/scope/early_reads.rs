// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Finds the `var`s that can be read before they are written. Only those have to start as
//! `undefined`, while most code gives a variable its value where it declares it.

use super::{NameList, pattern_names};
use crate::atom::Atom;
use crate::compiler::expr::unwrap_paren;
use crate::parser::ast::*;

/// How many variables fit into the sets of this analysis. That is as many as get a register,
/// so no other variable is worth a look.
pub(crate) const TRACKED: usize = 64;

/// The variables written so far, for code that nothing reaches. It keeps such code from
/// counting where paths meet again.
const UNREACHED: u64 = u64::MAX;

/// Returns the first `TRACKED` of `vars` that need an initial value, as one bit for each. The
/// function must not contain `eval` or `with`, whose accesses to variables are not visible.
pub(crate) fn early_reads(arena: &AstArena, body: &[StmtId], vars: &[Atom]) -> u64 {
    let tracked = &vars[..vars.len().min(TRACKED)];
    let marks = tracked.iter().fold(0, |marks, &atom| marks | mark(atom));
    // The bits without a variable are set from the start, so that the search can stop as soon as
    // all of them are.
    let unused = UNREACHED.checked_shl(vars.len() as u32).unwrap_or(0);
    let mut flow = Flow {
        arena,
        vars: tracked,
        marks,
        written: 0,
        early: unused,
        breaks: UNREACHED,
        continues: UNREACHED,
        far_continue: false,
    };
    for &stmt in body {
        flow.stmt(stmt);
    }
    flow.early
}

fn mark(atom: Atom) -> u64 {
    1 << (atom.0 % u64::BITS)
}

/// Follows the code in the order in which it runs. Loops need no second look, because each
/// further round starts with more variables written than the first one.
struct Flow<'a> {
    arena: &'a AstArena,
    vars: &'a [Atom],
    /// Has a bit for each variable, which others can share. Nearly all names in a script are
    /// not among the variables, and this tells them apart without a search.
    marks: u64,
    /// What every path to the current place has written, and what something may read too early.
    /// The second one only grows.
    written: u64,
    early: u64,
    /// What has been written at each `break` and `continue` of the statement around this place.
    /// Those with a label count for nothing, and `far_continue` tells that there was one.
    breaks: u64,
    continues: u64,
    far_continue: bool,
}

impl Flow<'_> {
    fn bits_of(&self, atom: Atom) -> u64 {
        if self.marks & mark(atom) == 0 {
            return 0;
        }
        let vars = self.vars.iter().enumerate();
        vars.fold(0, |bits, (index, &var)| {
            bits | u64::from(var == atom) << index
        })
    }

    /// Whether every variable has been written or needs its initial value anyway. The rest of the
    /// code around this place cannot change that, so nobody has to look at it.
    fn is_settled(&self) -> bool {
        self.early | self.written == UNREACHED
    }

    fn read(&mut self, atom: Atom) {
        self.early |= self.bits_of(atom) & !self.written;
    }

    fn write(&mut self, atom: Atom) {
        self.written |= self.bits_of(atom);
    }

    /// An inner declaration hides the variable in a part of the function. Telling the two apart
    /// is not worth the effort, so the variable gets its initial value.
    fn hide(&mut self, atom: Atom) {
        self.early |= self.bits_of(atom);
    }

    /// Follows code that may not run at all. It can still read too early, but nothing after it
    /// can rely on what it writes.
    fn maybe(&mut self, follow: impl FnOnce(&mut Self)) {
        let before = self.written;
        follow(self);
        self.written = before;
    }

    /// Follows a condition and returns what has been written when it is true and when it is not.
    /// In `a && (b = c)`, only a true result shows that `b` has a value.
    fn condition(&mut self, id: ExprId) -> (u64, u64) {
        if self.is_settled() {
            return (self.written, self.written);
        }
        self.deeper(|flow| flow.condition_kind(id))
            .unwrap_or((0, 0))
    }

    fn condition_kind(&mut self, id: ExprId) -> (u64, u64) {
        let id = unwrap_paren(self.arena, id);
        match self.arena.expr(id).kind {
            ExprKind::Unary {
                op: UnaryOp::Not,
                arg,
            } => {
                let (yes, no) = self.condition(arg);
                (no, yes)
            }
            ExprKind::Logical { op, left, right } if op != LogicalOp::Nullish => {
                let (yes, no) = self.condition(left);
                let and = op == LogicalOp::And;
                self.written = if and { yes } else { no };
                let (then_yes, then_no) = self.condition(right);
                if and {
                    (then_yes, no & then_no)
                } else {
                    (yes & then_yes, then_no)
                }
            }
            ExprKind::Boolean(true) => (self.written, UNREACHED),
            ExprKind::Number(number) if number >= 1.0 => (self.written, UNREACHED),
            _ => {
                self.expr(id);
                (self.written, self.written)
            }
        }
    }

    /// Goes one level down, unless the code is nested too deeply for the stack. Every variable
    /// then gets its initial value, as if there were no analysis.
    fn deeper<T>(&mut self, follow: impl FnOnce(&mut Self) -> T) -> Option<T> {
        let Ok(_guard) = crate::nesting::guard() else {
            self.early = UNREACHED;
            return None;
        };
        Some(follow(self))
    }

    fn expr(&mut self, id: ExprId) {
        if id.is_none() || self.is_settled() {
            return;
        }
        match self.arena.expr(id).kind {
            ExprKind::Identifier(atom) => self.read(atom),
            ExprKind::Number(_) | ExprKind::String(_) | ExprKind::This => {}
            _ => {
                self.deeper(|flow| flow.expr_kind(id));
            }
        }
    }

    fn exprs(&mut self, items: Range) {
        for &item in self.arena.expr_items(items) {
            self.expr(item);
        }
    }

    fn expr_kind(&mut self, id: ExprId) {
        let arena = self.arena;
        match &arena.expr(id).kind {
            ExprKind::Identifier(atom) => self.read(*atom),
            ExprKind::Number(_)
            | ExprKind::BigInt(_)
            | ExprKind::String(_)
            | ExprKind::RegExp { .. }
            | ExprKind::Boolean(_)
            | ExprKind::Null
            | ExprKind::This
            | ExprKind::Super
            | ExprKind::PrivateName(_)
            | ExprKind::MetaProperty { .. } => {}
            ExprKind::Array { elems } => {
                for elem in arena.array_elems(*elems) {
                    if let ArrayElem::Expr(value) = elem {
                        self.expr(*value);
                    }
                }
            }
            ExprKind::Object { props } => self.object(*props),
            ExprKind::Template { parts } => self.template(*parts),
            ExprKind::TaggedTemplate { tag, parts } => {
                self.expr(*tag);
                self.template(*parts);
            }
            ExprKind::Function(func) | ExprKind::Arrow(func) => self.closure(*func),
            ExprKind::Class(class) => self.class(*class),
            ExprKind::Unary { arg, .. }
            | ExprKind::Update { arg, .. }
            | ExprKind::Spread { arg }
            | ExprKind::Yield { arg, .. }
            | ExprKind::Await { arg }
            | ExprKind::Paren { inner: arg } => self.expr(*arg),
            ExprKind::Binary { left, right, .. } => {
                self.expr(*left);
                self.expr(*right);
            }
            ExprKind::Logical { op, left, right } if *op == LogicalOp::Nullish => {
                self.expr(*left);
                self.maybe(|flow| flow.expr(*right));
            }
            ExprKind::Logical { .. } => {
                let (yes, no) = self.condition(id);
                self.written = yes & no;
            }
            ExprKind::Conditional {
                test,
                consequent,
                alternate,
            } => {
                let (yes, no) = self.condition(*test);
                self.written = yes;
                self.expr(*consequent);
                let first = std::mem::replace(&mut self.written, no);
                self.expr(*alternate);
                self.written &= first;
            }
            ExprKind::Assign { op, target, value } => self.assign(*op, *target, *value),
            ExprKind::Sequence { items } | ExprKind::ImportCall { args: items } => {
                self.exprs(*items);
            }
            ExprKind::Member {
                object, property, ..
            } => {
                self.expr(*object);
                let before = self.written;
                if let MemberProp::Expr(key) = property {
                    self.expr(*key);
                }
                self.after_link(id, before);
            }
            ExprKind::Call { callee, args, .. } => {
                self.expr(*callee);
                let before = self.written;
                self.exprs(*args);
                self.after_link(id, before);
            }
            ExprKind::New { callee, args } => {
                self.expr(*callee);
                self.exprs(*args);
            }
        }
    }

    /// Forgets what the key or the arguments of a link have written if a `?.` in the same chain
    /// can skip them.
    fn after_link(&mut self, mut link: ExprId, before: u64) {
        loop {
            let (inner, optional) = match self.arena.expr(link).kind {
                ExprKind::Member {
                    object, optional, ..
                } => (object, optional),
                ExprKind::Call {
                    callee, optional, ..
                } => (callee, optional),
                _ => return,
            };
            if optional {
                self.written = before;
                return;
            }
            link = inner;
        }
    }

    fn assign(&mut self, op: AssignOp, target: ExprId, value: ExprId) {
        let target = unwrap_paren(self.arena, target);
        let name = match self.arena.expr(target).kind {
            ExprKind::Identifier(atom) => Some(atom),
            _ => None,
        };
        // A pattern counts as if it read its variables. Some of its default values may not run,
        // so nothing can rely on what they write.
        if name.is_none() || op != AssignOp::Assign {
            self.maybe(|flow| flow.expr(target));
        }
        if matches!(op, AssignOp::And | AssignOp::Or | AssignOp::Nullish) {
            return self.maybe(|flow| flow.expr(value));
        }
        self.expr(value);
        if let Some(atom) = name {
            self.write(atom);
        }
    }

    fn object(&mut self, props: Range) {
        let arena = self.arena;
        for prop in arena.prop_items(props) {
            match &arena.props[prop.0 as usize] {
                PropAst::Init { key, value, .. } => {
                    self.key(key);
                    self.expr(*value);
                }
                PropAst::Method { key, func, .. } => {
                    self.key(key);
                    self.closure(*func);
                }
                PropAst::Spread { arg } => self.expr(*arg),
                PropAst::CoverInitialized { init, .. } => self.expr(*init),
            }
        }
    }

    fn key(&mut self, key: &PropKey) {
        if let PropKey::Computed(key) = key {
            self.expr(*key);
        }
    }

    fn template(&mut self, parts: Range) {
        for part in self.arena.template_parts(parts) {
            if let TemplatePart::Expr(value) = part {
                self.expr(*value);
            }
        }
    }

    /// A function can run at any time after it exists, so it counts as if it read all its names
    /// right here. The parser has collected those, including the names of inner functions.
    fn closure(&mut self, func: FnId) {
        let arena = self.arena;
        let node = &arena.functions[func.0 as usize];
        for &name in arena.names(node.lazy_refs) {
            self.read(name);
        }
        self.maybe(|flow| {
            for &param in arena.pat_items(node.params) {
                flow.pattern(param);
            }
        });
    }

    fn class(&mut self, class: ClassId) {
        let arena = self.arena;
        let node = &arena.classes[class.0 as usize];
        self.expr(node.heritage);
        for elem in arena.class_elems(node.elems) {
            match elem {
                ClassElementAst::Method { key, func, .. } => {
                    self.key(key);
                    self.closure(*func);
                }
                ClassElementAst::Field { key, value, .. } => {
                    self.key(key);
                    self.maybe(|flow| flow.expr(*value));
                }
                ClassElementAst::StaticBlock { body, .. } => {
                    self.maybe(|flow| flow.stmts(*body));
                }
            }
        }
    }

    /// Follows the expressions inside a binding pattern. A default value runs only when the
    /// value is missing.
    fn pattern(&mut self, id: PatId) {
        if id.is_none() {
            return;
        }
        let arena = self.arena;
        match &arena.pat(id).kind {
            PatKind::Ident(_) => {}
            PatKind::Array { elems } => {
                for &elem in arena.pat_items(*elems) {
                    self.pattern(elem);
                }
            }
            PatKind::Object { props } => {
                for prop in arena.pat_props(*props) {
                    match prop {
                        PatProp::KeyValue { key, value } => {
                            self.key(key);
                            self.pattern(*value);
                        }
                        PatProp::Shorthand { init, .. } => self.maybe(|flow| flow.expr(*init)),
                        PatProp::Rest(rest) => self.pattern(*rest),
                    }
                }
            }
            PatKind::Default { pat, init } => {
                self.maybe(|flow| flow.expr(*init));
                self.pattern(*pat);
            }
            PatKind::Rest(inner) => self.pattern(*inner),
        }
    }

    fn bind(&mut self, kind: VarKind, pat: PatId) {
        // A `catch` can do without one.
        if pat.is_none() {
            return;
        }
        let arena = self.arena;
        if let (VarKind::Var, PatKind::Ident(atom)) = (kind, &arena.pat(pat).kind) {
            return self.write(*atom);
        }
        self.pattern(pat);
        let mut names = NameList::new();
        pattern_names(self.arena, pat, &mut names);
        for (atom, _) in names {
            match kind {
                VarKind::Var => self.write(atom),
                _ => self.hide(atom),
            }
        }
    }

    fn declare(&mut self, kind: VarKind, decls: Range) {
        for decl in self.arena.declarators(decls) {
            self.expr(decl.init);
            // Without an initial value, `var a` does nothing at all: a variable that has a value
            // already keeps it.
            if kind != VarKind::Var || !decl.init.is_none() {
                self.bind(kind, decl.pat);
            }
        }
    }

    fn stmts(&mut self, body: Range) {
        for &stmt in self.arena.stmt_items(body) {
            self.stmt(stmt);
        }
    }

    fn stmt(&mut self, id: StmtId) {
        if id.is_none() || self.early == UNREACHED {
            return;
        }
        // A function exists before the statements above it. A `let` hides a variable in all
        // cases of a `switch`, and the next case can start with less than this one ends with.
        let declares = matches!(
            self.arena.stmt(id).kind,
            StmtKind::FunctionDecl { .. } | StmtKind::ClassDecl { .. } | StmtKind::VarDecl { .. }
        );
        if declares || !self.is_settled() {
            self.deeper(|flow| flow.stmt_kind(id));
        }
    }

    fn stmt_kind(&mut self, id: StmtId) {
        let arena = self.arena;
        match &arena.stmt(id).kind {
            StmtKind::Empty | StmtKind::Debugger => {}
            StmtKind::Block { body } => self.stmts(*body),
            StmtKind::Expr { expr } => self.expr(*expr),
            StmtKind::VarDecl { kind, decls } => self.declare(*kind, *decls),
            StmtKind::If { .. } => self.if_chain(id),
            StmtKind::For {
                init,
                test,
                update,
                body,
            } => {
                match init {
                    ForInit::None => {}
                    ForInit::Expr(expr) => self.expr(*expr),
                    ForInit::Var(kind, decls) => self.declare(*kind, *decls),
                }
                self.repeat(*test, *update, *body);
            }
            StmtKind::While { test, body } => self.repeat(*test, ExprId::NONE, *body),
            StmtKind::DoWhile { body, test } => {
                let breaks = self.loop_body(*body);
                let (_, no) = self.condition(*test);
                self.written = no & breaks;
            }
            StmtKind::ForIn { left, right, body }
            | StmtKind::ForOf {
                left, right, body, ..
            } => {
                self.expr(*right);
                self.maybe(|flow| {
                    flow.loop_head(left);
                    flow.loop_body(*body);
                });
            }
            StmtKind::Switch {
                discriminant,
                cases,
            } => self.switch(*discriminant, *cases),
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => self.try_stmt(*block, handler.as_ref(), *finalizer),
            StmtKind::Throw { arg } | StmtKind::Return { arg } => {
                self.expr(*arg);
                self.written = UNREACHED;
            }
            StmtKind::Break { label } => {
                if label.is_none() {
                    self.breaks &= self.written;
                }
                self.written = UNREACHED;
            }
            StmtKind::Continue { label } => {
                match label {
                    None => self.continues &= self.written,
                    Some(_) => self.far_continue = true,
                }
                self.written = UNREACHED;
            }
            StmtKind::With { .. } => self.early = UNREACHED,
            StmtKind::Labeled { body, .. } => self.maybe(|flow| flow.stmt(*body)),
            StmtKind::FunctionDecl { func } => {
                // It exists before the statements above it run, so one of those can call it when
                // nothing has been written yet.
                if let Some(name) = arena.functions[func.0 as usize].name {
                    self.hide(name);
                }
                let before = std::mem::take(&mut self.written);
                self.closure(*func);
                self.written = before;
            }
            StmtKind::ClassDecl { class } => {
                if let Some(name) = arena.classes[class.0 as usize].name {
                    self.hide(name);
                }
                self.class(*class);
            }
        }
    }

    fn if_chain(&mut self, mut id: StmtId) {
        let mut end = UNREACHED;
        while let StmtKind::If {
            test,
            consequent,
            alternate,
        } = self.arena.stmt(id).kind
        {
            let (yes, no) = self.condition(test);
            self.written = yes;
            self.stmt(consequent);
            end &= self.written;
            self.written = no;
            if alternate.is_none() {
                self.written &= end;
                return;
            }
            id = alternate;
        }
        self.stmt(id);
        self.written &= end;
    }

    fn repeat(&mut self, test: ExprId, update: ExprId, body: StmtId) {
        let (yes, no) = match test.is_none() {
            true => (self.written, UNREACHED),
            false => self.condition(test),
        };
        self.written = yes;
        let breaks = self.loop_body(body);
        self.expr(update);
        self.written = no & breaks;
    }

    fn loop_head(&mut self, head: &ForHead) {
        match head {
            ForHead::Var(kind, decls) => {
                for decl in self.arena.declarators(*decls) {
                    self.expr(decl.init);
                    self.bind(*kind, decl.pat);
                }
            }
            ForHead::Expr(target) => {
                match self.arena.expr(unwrap_paren(self.arena, *target)).kind {
                    ExprKind::Identifier(atom) => self.write(atom),
                    _ => self.maybe(|flow| flow.expr(*target)),
                }
            }
        }
    }

    /// Follows the body of a loop up to where the next round starts, and returns what has been
    /// written when a `break` ends the loop.
    fn loop_body(&mut self, body: StmtId) -> u64 {
        let start = self.written;
        let breaks = std::mem::replace(&mut self.breaks, UNREACHED);
        let continues = std::mem::replace(&mut self.continues, UNREACHED);
        self.stmt(body);
        self.written &= self.continues;
        if self.far_continue {
            self.written &= start;
        }
        self.continues = continues;
        std::mem::replace(&mut self.breaks, breaks)
    }

    fn switch(&mut self, discriminant: ExprId, cases: Range) {
        self.expr(discriminant);
        let start = self.written;
        let cases = self.arena.cases(cases);
        for case in cases {
            self.expr(case.test);
        }
        let outer = std::mem::replace(&mut self.breaks, UNREACHED);
        for case in cases {
            // The clause above can run into this one, but then it has written even more than the
            // code in front of the `switch`.
            self.written = start;
            self.stmts(case.consequent);
        }
        if !cases.iter().any(|case| case.test.is_none()) {
            self.written &= start;
        }
        self.written &= std::mem::replace(&mut self.breaks, outer);
    }

    fn try_stmt(&mut self, block: StmtId, handler: Option<&CatchClause>, finalizer: StmtId) {
        let start = self.written;
        self.stmt(block);
        let mut end = self.written;
        if let Some(clause) = handler {
            // The block can fail before it writes anything, so only what was written in front of
            // it counts.
            self.written = start;
            self.bind(VarKind::Let, clause.param);
            self.stmt(clause.body);
            end &= self.written;
        }
        if !finalizer.is_none() {
            self.written = start;
            self.stmt(finalizer);
            end |= self.written;
        }
        self.written = end;
    }
}
