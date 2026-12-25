// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Classifies how a function uses a simple rest parameter so the compiler can
//! keep its elements in registers when no eager array is needed.

use crate::atom::Atom;
use crate::compiler::emit::Compiler;
use crate::nesting::NestingGuard;
use crate::parser::ast::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RestUse {
    Array,
    LengthOnly,
    Kept,
}

impl Compiler<'_> {
    pub(super) fn rest_param_use(&self, fn_id: FnId, rest_atom: Atom) -> RestUse {
        let Some(func) = self.arena.functions.get(fn_id.0 as usize) else {
            return RestUse::Array;
        };
        let scan = RestScan {
            compiler: self,
            arena: self.arena,
            rest_atom,
            disqualified: false,
            length_read: false,
            fast_use: false,
            plain_read: false,
            unconditional_plain_read: false,
            nested: 0,
            branch_depth: 0,
        };
        scan.run(func)
    }
}

struct RestScan<'a> {
    compiler: &'a Compiler<'a>,
    arena: &'a AstArena,
    rest_atom: Atom,
    disqualified: bool,
    length_read: bool,
    fast_use: bool,
    plain_read: bool,
    unconditional_plain_read: bool,
    nested: u32,
    branch_depth: u32,
}

impl RestScan<'_> {
    fn run(mut self, func: &FunctionAst) -> RestUse {
        self.function(func);
        if self.disqualified {
            return RestUse::Array;
        }
        if self.length_read && !self.fast_use && !self.plain_read {
            return RestUse::LengthOnly;
        }
        if self.fast_use || !self.unconditional_plain_read {
            return RestUse::Kept;
        }
        RestUse::Array
    }

    /// Goes one level down, unless the code is nested too deeply for the stack. The function then
    /// gets an ordinary array, which is right for every use.
    fn deeper(&mut self) -> Option<NestingGuard> {
        let guard = crate::nesting::guard().ok();
        self.disqualified |= guard.is_none();
        guard
    }

    fn note_plain_read(&mut self) {
        self.plain_read = true;
        if self.branch_depth == 0 {
            self.unconditional_plain_read = true;
        }
    }

    fn strip(&self, mut id: ExprId) -> ExprId {
        loop {
            match &self.arena.expr(id).kind {
                ExprKind::Paren { inner } => id = *inner,
                _ => return id,
            }
        }
    }

    fn is_rest(&self, id: ExprId) -> bool {
        matches!(
            &self.arena.expr(self.strip(id)).kind,
            ExprKind::Identifier(atom) if *atom == self.rest_atom
        )
    }

    fn in_branch<F: FnOnce(&mut Self)>(&mut self, f: F) {
        self.branch_depth += 1;
        f(self);
        self.branch_depth -= 1;
    }

    fn function(&mut self, func: &FunctionAst) {
        if func.has_direct_eval {
            self.disqualified = true;
        }
        let arena = self.arena;
        for &pat in arena.pat_items(func.params) {
            self.pattern_defaults(pat);
        }
        if func.lazy.has(LazyBits::PREPARSED) {
            // A skipped function has no statements to look at, only the names it takes from
            // outside. If the rest list is among them, it must exist as an ordinary array.
            if func.lazy.has(LazyBits::NO_REFS)
                || arena.names(func.free_refs).contains(&self.rest_atom)
            {
                self.disqualified = true;
            }
            return;
        }
        if !func.body.is_empty() {
            for &stmt in arena.stmt_items(func.body) {
                self.stmt(stmt);
            }
        }
        if !func.expr_body.is_none() {
            let expr_body = func.expr_body;
            self.expr(expr_body, false);
        }
    }

    fn nested_function(&mut self, id: FnId) {
        let arena = self.arena;
        let Some(func) = arena.functions.get(id.0 as usize) else {
            return;
        };
        self.nested += 1;
        self.function(func);
        self.nested -= 1;
    }

    fn pattern_declares(&mut self, pat: PatId) {
        if pat.is_none() {
            return;
        }
        let Some(_guard) = self.deeper() else {
            return;
        };
        let arena = self.arena;
        match &arena.pat(pat).kind {
            PatKind::Ident(atom) => {
                if *atom == self.rest_atom {
                    self.disqualified = true;
                }
            }
            PatKind::Default { pat, .. } | PatKind::Rest(pat) => {
                let inner = *pat;
                self.pattern_declares(inner);
            }
            PatKind::Array { elems } => {
                let elems = *elems;
                for &elem in arena.pat_items(elems) {
                    self.pattern_declares(elem);
                }
            }
            PatKind::Object { props } => {
                let props = *props;
                for prop in arena.pat_props(props) {
                    match prop {
                        PatProp::KeyValue { value, .. } => self.pattern_declares(*value),
                        PatProp::Shorthand { name, .. } => {
                            if *name == self.rest_atom {
                                self.disqualified = true;
                            }
                        }
                        PatProp::Rest(inner) => self.pattern_declares(*inner),
                    }
                }
            }
        }
    }

    fn prop_key(&mut self, key: PropKey) {
        if let PropKey::Computed(expr) = key {
            self.expr(expr, false);
        }
    }

    fn pattern_defaults(&mut self, pat: PatId) {
        if pat.is_none() {
            return;
        }
        let Some(_guard) = self.deeper() else {
            return;
        };
        let arena = self.arena;
        match &arena.pat(pat).kind {
            PatKind::Ident(_) => {}
            PatKind::Default { pat, init } => {
                let (inner, init) = (*pat, *init);
                self.pattern_defaults(inner);
                self.expr(init, false);
            }
            PatKind::Rest(inner) => {
                let inner = *inner;
                self.pattern_defaults(inner);
            }
            PatKind::Array { elems } => {
                let elems = *elems;
                for &elem in arena.pat_items(elems) {
                    self.pattern_defaults(elem);
                }
            }
            PatKind::Object { props } => {
                let props = *props;
                for prop in arena.pat_props(props) {
                    match prop {
                        PatProp::KeyValue { key, value } => {
                            let (key, value) = (*key, *value);
                            self.prop_key(key);
                            self.pattern_defaults(value);
                        }
                        PatProp::Shorthand { init, .. } => {
                            let init = *init;
                            if !init.is_none() {
                                self.expr(init, false);
                            }
                        }
                        PatProp::Rest(inner) => {
                            let inner = *inner;
                            self.pattern_defaults(inner);
                        }
                    }
                }
            }
        }
    }

    fn pattern_writes(&mut self, pat: PatId) {
        if pat.is_none() {
            return;
        }
        let Some(_guard) = self.deeper() else {
            return;
        };
        let arena = self.arena;
        match &arena.pat(pat).kind {
            PatKind::Ident(atom) => {
                if *atom == self.rest_atom {
                    self.disqualified = true;
                }
            }
            PatKind::Default { pat, init } => {
                let (inner, init) = (*pat, *init);
                self.pattern_writes(inner);
                self.expr(init, false);
            }
            PatKind::Rest(inner) => {
                let inner = *inner;
                self.pattern_writes(inner);
            }
            PatKind::Array { elems } => {
                let elems = *elems;
                for &elem in arena.pat_items(elems) {
                    self.pattern_writes(elem);
                }
            }
            PatKind::Object { props } => {
                let props = *props;
                for prop in arena.pat_props(props) {
                    match prop {
                        PatProp::KeyValue { key, value } => {
                            let (key, value) = (*key, *value);
                            self.prop_key(key);
                            self.pattern_writes(value);
                        }
                        PatProp::Shorthand { name, init } => {
                            let (name, init) = (*name, *init);
                            if name == self.rest_atom {
                                self.disqualified = true;
                            }
                            if !init.is_none() {
                                self.expr(init, false);
                            }
                        }
                        PatProp::Rest(inner) => {
                            let inner = *inner;
                            self.pattern_writes(inner);
                        }
                    }
                }
            }
        }
    }

    fn class(&mut self, id: ClassId) {
        let arena = self.arena;
        let Some(class) = arena.classes.get(id.0 as usize) else {
            return;
        };
        let (heritage, elems) = (class.heritage, class.elems);
        if !heritage.is_none() {
            self.expr(heritage, false);
        }
        for elem in arena.class_elems(elems) {
            match elem {
                ClassElementAst::Method { key, func, .. } => {
                    let (key, func) = (*key, *func);
                    self.prop_key(key);
                    self.nested_function(func);
                }
                ClassElementAst::Field { key, value, .. } => {
                    let (key, value) = (*key, *value);
                    self.prop_key(key);
                    self.nested += 1;
                    self.expr(value, false);
                    self.nested -= 1;
                }
                ClassElementAst::StaticBlock { body, .. } => {
                    let body = *body;
                    self.nested += 1;
                    for &stmt in arena.stmt_items(body) {
                        self.stmt(stmt);
                    }
                    self.nested -= 1;
                }
            }
        }
    }

    fn delete_target(&mut self, arg: ExprId) {
        let arena = self.arena;
        let id = self.strip(arg);
        match &arena.expr(id).kind {
            ExprKind::Identifier(atom) => {
                if *atom == self.rest_atom {
                    self.disqualified = true;
                }
            }
            ExprKind::Member {
                object, property, ..
            } if self.is_rest(*object) => {
                let property = *property;
                if self.nested > 0 {
                    self.disqualified = true;
                } else {
                    self.note_plain_read();
                }
                if let MemberProp::Expr(key) = property {
                    self.expr(key, false);
                }
            }
            _ => self.expr(arg, false),
        }
    }

    fn scan_call_callee(&mut self, callee: ExprId) {
        let arena = self.arena;
        let stripped = self.strip(callee);
        let ExprKind::Member {
            object, property, ..
        } = &arena.expr(stripped).kind
        else {
            self.expr(callee, false);
            return;
        };
        let (object, property) = (*object, *property);
        if !self.is_rest(object) {
            self.expr(callee, false);
            return;
        }
        if self.nested > 0 {
            self.disqualified = true;
        } else {
            self.note_plain_read();
        }
        if let MemberProp::Expr(key) = property {
            self.expr(key, false);
        }
    }

    fn scan_call_args(&mut self, id: ExprId, callee: ExprId, args: Range, optional: bool) {
        let arena = self.arena;
        let arg_ids = arena.expr_items(args);
        let trailing = self.nested == 0
            && !optional
            && !matches!(arena.expr(self.strip(callee)).kind, ExprKind::Super)
            && !self.compiler.chain_needs_optional(id);
        if trailing && self.scan_trailing_rest(arg_ids) {
            return;
        }
        for &arg in arg_ids {
            self.expr(arg, false);
        }
    }

    fn scan_trailing_rest(&mut self, arg_ids: &[ExprId]) -> bool {
        let Some((&last, prefix)) = arg_ids.split_last() else {
            return false;
        };
        let ExprKind::Spread { arg } = self.arena.expr(last).kind else {
            return false;
        };
        if !self.is_rest(arg) {
            return false;
        }
        if prefix
            .iter()
            .any(|&id| matches!(self.arena.expr(id).kind, ExprKind::Spread { .. }))
        {
            return false;
        }
        self.fast_use = true;
        for &arg in prefix {
            self.expr(arg, false);
        }
        true
    }

    fn template(&mut self, parts: Range) {
        let arena = self.arena;
        for part in arena.template_parts(parts) {
            if let TemplatePart::Expr(id) = part {
                let id = *id;
                self.expr(id, false);
            }
        }
    }

    /// The parser accepts chains of these operators that are longer than the stack is deep, as
    /// it does not recurse for them either.
    fn expr(&mut self, mut id: ExprId, mut write: bool) {
        if id.is_none() {
            return;
        }
        let Some(_guard) = self.deeper() else {
            return;
        };
        let arena = self.arena;
        let depth = self.branch_depth;
        loop {
            let next = match arena.expr(id).kind {
                ExprKind::Binary { left, right, .. } => {
                    self.expr(right, false);
                    left
                }
                ExprKind::Logical { left, right, .. } => {
                    self.in_branch(|scan| scan.expr(right, false));
                    left
                }
                ExprKind::Conditional {
                    test,
                    consequent,
                    alternate,
                } => {
                    self.expr(test, false);
                    self.branch_depth += 1;
                    self.expr(consequent, false);
                    alternate
                }
                _ => break,
            };
            (id, write) = (next, false);
        }
        self.operand(id, write);
        self.branch_depth = depth;
    }

    fn operand(&mut self, id: ExprId, write: bool) {
        let arena = self.arena;
        match &arena.expr(id).kind {
            ExprKind::Binary { .. }
            | ExprKind::Logical { .. }
            | ExprKind::Conditional { .. }
            | ExprKind::Number(_)
            | ExprKind::BigInt(_)
            | ExprKind::String(_)
            | ExprKind::RegExp { .. }
            | ExprKind::Boolean(_)
            | ExprKind::Null
            | ExprKind::This
            | ExprKind::Super
            | ExprKind::MetaProperty { .. }
            | ExprKind::PrivateName(_)
            | ExprKind::ConstArray(_) => {}
            ExprKind::Identifier(atom) => {
                let atom = *atom;
                if atom != self.rest_atom {
                    return;
                }
                if write || self.nested > 0 {
                    self.disqualified = true;
                } else {
                    self.note_plain_read();
                }
            }
            ExprKind::Paren { inner } => {
                let inner = *inner;
                self.expr(inner, write);
            }
            ExprKind::Assign { target, value, .. } => {
                let (target, value) = (*target, *value);
                self.expr(target, true);
                self.expr(value, false);
            }
            ExprKind::Update { arg, .. } => {
                let arg = *arg;
                self.expr(arg, true);
            }
            ExprKind::Unary { op, arg } => {
                let (op, arg) = (*op, *arg);
                if op == UnaryOp::Delete {
                    self.delete_target(arg);
                } else {
                    self.expr(arg, false);
                }
            }
            ExprKind::Sequence { items } => {
                let items = *items;
                for &item in arena.expr_items(items) {
                    self.expr(item, false);
                }
            }
            ExprKind::Array { elems } => {
                let elems = *elems;
                for elem in arena.array_elems(elems) {
                    if let ArrayElem::Expr(id) = elem {
                        let id = *id;
                        self.expr(id, write);
                    }
                }
            }
            ExprKind::Object { props } => {
                let props = *props;
                for &prop_id in arena.prop_items(props) {
                    let prop = &arena.props[prop_id.0 as usize];
                    match prop {
                        PropAst::Init { key, value, .. } => {
                            let (key, value) = (*key, *value);
                            self.prop_key(key);
                            self.expr(value, write);
                        }
                        PropAst::Method { key, func, .. } => {
                            let (key, func) = (*key, *func);
                            self.prop_key(key);
                            self.nested_function(func);
                        }
                        PropAst::Spread { arg } => {
                            let arg = *arg;
                            self.expr(arg, write);
                        }
                        PropAst::CoverInitialized { name, init } => {
                            let (name, init) = (*name, *init);
                            if write && name == self.rest_atom {
                                self.disqualified = true;
                            }
                            self.expr(init, false);
                        }
                    }
                }
            }
            ExprKind::Spread { arg } => {
                let arg = *arg;
                self.expr(arg, write);
            }
            ExprKind::Member {
                object,
                property,
                optional,
            } => {
                let (object, property, optional) = (*object, *property, *optional);
                self.member(object, property, optional, write);
            }
            ExprKind::Call {
                callee,
                args,
                optional,
            } => {
                let (callee, args, optional) = (*callee, *args, *optional);
                if self.compiler.is_direct_eval_callee(callee) {
                    self.disqualified = true;
                }
                self.scan_call_callee(callee);
                self.scan_call_args(id, callee, args, optional);
            }
            ExprKind::New { callee, args } => {
                let (callee, args) = (*callee, *args);
                self.expr(callee, false);
                let arg_ids = arena.expr_items(args);
                if self.nested == 0 && self.scan_trailing_rest(arg_ids) {
                    return;
                }
                for &arg in arg_ids {
                    self.expr(arg, false);
                }
            }
            ExprKind::Template { parts } => {
                let parts = *parts;
                self.template(parts);
            }
            ExprKind::TaggedTemplate { tag, parts } => {
                let (tag, parts) = (*tag, *parts);
                self.expr(tag, false);
                self.template(parts);
            }
            ExprKind::Yield { arg, .. } => {
                let arg = *arg;
                if !arg.is_none() {
                    self.expr(arg, false);
                }
            }
            ExprKind::Await { arg } => {
                let arg = *arg;
                self.expr(arg, false);
            }
            ExprKind::ImportCall { args } => {
                let args = *args;
                for &arg in arena.expr_items(args) {
                    self.expr(arg, false);
                }
            }
            ExprKind::Function(func) | ExprKind::Arrow(func) => {
                let func = *func;
                self.nested_function(func);
            }
            ExprKind::Class(class) => {
                let class = *class;
                self.class(class);
            }
        }
    }

    fn member(&mut self, object: ExprId, property: MemberProp, optional: bool, write: bool) {
        if self.is_rest(object) {
            if self.nested > 0 {
                self.disqualified = true;
            } else if !write
                && !optional
                && matches!(property, MemberProp::Ident(atom) if atom == Atom::LENGTH)
            {
                self.length_read = true;
            } else if !write && !optional && matches!(property, MemberProp::Expr(_)) {
                self.fast_use = true;
            } else {
                self.note_plain_read();
            }
            if let MemberProp::Expr(key) = property {
                self.expr(key, false);
            }
            return;
        }
        self.expr(object, false);
        if let MemberProp::Expr(key) = property {
            self.expr(key, false);
        }
    }

    fn var_decl(&mut self, kind: VarKind, decls: Range) {
        let arena = self.arena;
        for decl in arena.declarators(decls) {
            let (pat, init) = (decl.pat, decl.init);
            self.pattern_declares(pat);
            self.pattern_defaults(pat);
            if !init.is_none() {
                self.expr(init, false);
                if kind == VarKind::Var {
                    self.pattern_writes(pat);
                }
            }
        }
    }

    fn for_head(&mut self, head: &ForHead) {
        let arena = self.arena;
        match head {
            ForHead::Expr(expr) => {
                let expr = *expr;
                self.expr(expr, true);
            }
            ForHead::Var(kind, decls) => {
                let (kind, decls) = (*kind, *decls);
                for decl in arena.declarators(decls) {
                    let pat = decl.pat;
                    self.pattern_declares(pat);
                    self.pattern_defaults(pat);
                    if kind == VarKind::Var {
                        self.pattern_writes(pat);
                    }
                }
            }
        }
    }

    fn if_chain(&mut self, mut id: StmtId) {
        let arena = self.arena;
        let depth = self.branch_depth;
        while let StmtKind::If {
            test,
            consequent,
            alternate,
        } = arena.stmt(id).kind
        {
            self.expr(test, false);
            self.branch_depth = depth + 1;
            self.stmt(consequent);
            id = alternate;
            if id.is_none() {
                break;
            }
        }
        self.stmt(id);
        self.branch_depth = depth;
    }

    fn stmt(&mut self, id: StmtId) {
        if id.is_none() {
            return;
        }
        let Some(_guard) = self.deeper() else {
            return;
        };
        let arena = self.arena;
        match &arena.stmt(id).kind {
            StmtKind::Block { body } => {
                let body = *body;
                for &stmt in arena.stmt_items(body) {
                    self.stmt(stmt);
                }
            }
            StmtKind::Empty | StmtKind::Break { .. } | StmtKind::Continue { .. } => {}
            StmtKind::Debugger => {}
            StmtKind::Expr { expr } => {
                let expr = *expr;
                self.expr(expr, false);
            }
            StmtKind::VarDecl { kind, decls } => {
                let (kind, decls) = (*kind, *decls);
                self.var_decl(kind, decls);
            }
            StmtKind::If { .. } => self.if_chain(id),
            StmtKind::For {
                init,
                test,
                update,
                body,
            } => {
                let (test, update, body) = (*test, *update, *body);
                match init {
                    ForInit::None => {}
                    ForInit::Expr(expr) => {
                        let expr = *expr;
                        self.expr(expr, false);
                    }
                    ForInit::Var(kind, decls) => {
                        let (kind, decls) = (*kind, *decls);
                        self.var_decl(kind, decls);
                    }
                }
                self.in_branch(|scan| {
                    if !test.is_none() {
                        scan.expr(test, false);
                    }
                    if !update.is_none() {
                        scan.expr(update, false);
                    }
                    scan.stmt(body);
                });
            }
            StmtKind::ForIn { left, right, body }
            | StmtKind::ForOf {
                left, right, body, ..
            } => {
                let (right, body) = (*right, *body);
                self.expr(right, false);
                self.for_head(left);
                self.in_branch(|scan| scan.stmt(body));
            }
            StmtKind::While { test, body } => {
                let (test, body) = (*test, *body);
                self.expr(test, false);
                self.in_branch(|scan| scan.stmt(body));
            }
            StmtKind::DoWhile { body, test } => {
                let (body, test) = (*body, *test);
                self.stmt(body);
                self.expr(test, false);
            }
            StmtKind::Switch {
                discriminant,
                cases,
            } => {
                let (discriminant, cases) = (*discriminant, *cases);
                self.expr(discriminant, false);
                for case in arena.cases(cases) {
                    let (test, consequent) = (case.test, case.consequent);
                    self.in_branch(|scan| {
                        if !test.is_none() {
                            scan.expr(test, false);
                        }
                        for &stmt in arena.stmt_items(consequent) {
                            scan.stmt(stmt);
                        }
                    });
                }
            }
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => {
                let (block, finalizer) = (*block, *finalizer);
                self.stmt(block);
                if let Some(clause) = handler {
                    let (param, body) = (clause.param, clause.body);
                    self.pattern_declares(param);
                    self.pattern_defaults(param);
                    self.in_branch(|scan| scan.stmt(body));
                }
                if !finalizer.is_none() {
                    self.stmt(finalizer);
                }
            }
            StmtKind::Throw { arg } | StmtKind::Return { arg } => {
                let arg = *arg;
                if !arg.is_none() {
                    self.expr(arg, false);
                }
            }
            StmtKind::With { object, body } => {
                let (object, body) = (*object, *body);
                self.disqualified = true;
                self.expr(object, false);
                self.stmt(body);
            }
            StmtKind::Labeled { body, .. } => {
                let body = *body;
                self.stmt(body);
            }
            StmtKind::FunctionDecl { func } => {
                let func = *func;
                if arena.functions[func.0 as usize].name == Some(self.rest_atom) {
                    self.disqualified = true;
                }
                self.nested_function(func);
            }
            StmtKind::ClassDecl { class } => {
                let class = *class;
                if arena.classes.get(class.0 as usize).and_then(|c| c.name) == Some(self.rest_atom)
                {
                    self.disqualified = true;
                }
                self.class(class);
            }
        }
    }
}
