// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Decides whether a sloppy function needs a parameter-mapped `arguments` object.

use super::{ParamKind, ParamPlan};
use crate::atom::Atom;
use crate::compiler::emit::Compiler;
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::*;

impl Compiler<'_> {
    /// Returns the `CreateArguments` payload: 0 unmapped, or `(const_index << 1) | 1` mapped.
    pub(super) fn arguments_map_payload(
        &mut self,
        fn_id: FnId,
        plans: &[ParamPlan],
        span: Span,
    ) -> Result<u32, JsError> {
        let _ = span;
        if plans.is_empty() {
            return Ok(0);
        }
        let mut params: Vec<Atom> = Vec::with_capacity(plans.len());
        for plan in plans {
            if !matches!(plan.kind, ParamKind::Simple) {
                return Ok(0);
            }
            match &self.arena.pat(plan.pat).kind {
                PatKind::Ident(atom) => params.push(*atom),
                _ => return Ok(0),
            }
        }
        let length_atom = self.atoms.intern("length");
        let apply_atom = self.atoms.intern("apply");
        let call_atom = self.atoms.intern("call");
        let slice_atom = self.atoms.intern("slice");
        let arena = self.arena;
        let Some(func) = arena.functions.get(fn_id.0 as usize) else {
            return Ok(0);
        };
        let scan = Scan {
            arena,
            params: &params,
            args_atom: self.atom_arguments,
            length_atom,
            apply_atom,
            call_atom,
            slice_atom,
            mapped: false,
        };
        if !scan.run(func) {
            return Ok(0);
        }
        let mut units: Vec<u16> = Vec::with_capacity(params.len());
        for (index, atom) in params.iter().enumerate() {
            let duplicated_later = params[index + 1..].iter().any(|other| other == atom);
            let slot = plans[index].slot;
            if duplicated_later || slot == 0 {
                units.push(0);
            } else {
                units.push(u16::from(slot));
            }
        }
        if units.iter().all(|&unit| unit == 0) {
            return Ok(0);
        }
        let bytes: Vec<u8> = units
            .iter()
            .map(|&unit| u8::try_from(unit).unwrap_or(0))
            .collect();
        let string = self.heap.strings.intern_latin1(&bytes);
        let index = self.intern_const(crate::value::Value::from_string(string))?;
        Ok((u32::from(index) << 1) | 1)
    }
}

struct Scan<'a> {
    arena: &'a AstArena,
    params: &'a [Atom],
    args_atom: Atom,
    length_atom: Atom,
    apply_atom: Atom,
    call_atom: Atom,
    slice_atom: Atom,
    mapped: bool,
}

impl Scan<'_> {
    fn run(mut self, func: &FunctionAst) -> bool {
        self.function(func, true);
        self.mapped
    }

    fn is_param(&self, atom: Atom) -> bool {
        self.params.contains(&atom)
    }

    fn strip(&self, mut id: ExprId) -> ExprId {
        loop {
            match &self.arena.expr(id).kind {
                ExprKind::Paren { inner } => id = *inner,
                _ => return id,
            }
        }
    }

    fn is_args(&self, id: ExprId) -> bool {
        matches!(&self.arena.expr(self.strip(id)).kind,
            ExprKind::Identifier(atom) if *atom == self.args_atom)
    }

    fn note_write(&mut self, atom: Atom, visible: bool) {
        if self.is_param(atom) {
            self.mapped = true;
        }
        if visible && atom == self.args_atom {
            self.mapped = true;
        }
    }

    fn function(&mut self, func: &FunctionAst, visible: bool) {
        if func.has_direct_eval {
            self.mapped = true;
        }
        if func.name.is_some_and(|name| self.is_param(name)) {
            self.mapped = true;
        }
        let arena = self.arena;
        for &pat in arena.pat_items(func.params) {
            self.pattern_defaults(pat, visible);
        }
        if !func.body.is_empty() {
            for &stmt in arena.stmt_items(func.body) {
                self.stmt(stmt, visible);
            }
        }
        if !func.expr_body.is_none() {
            let expr_body = func.expr_body;
            self.expr(expr_body, visible, false);
        }
    }

    fn nested_function(&mut self, id: FnId, visible: bool) {
        let arena = self.arena;
        let Some(func) = arena.functions.get(id.0 as usize) else {
            return;
        };
        let nested_visible = visible && func.is_arrow;
        self.function(func, nested_visible);
    }

    fn template(&mut self, parts: Range, visible: bool) {
        let arena = self.arena;
        for part in arena.template_parts(parts) {
            if let TemplatePart::Expr(id) = part {
                let id = *id;
                self.expr(id, visible, false);
            }
        }
    }

    fn prop_key(&mut self, key: PropKey, visible: bool) {
        if let PropKey::Computed(expr) = key {
            self.expr(expr, visible, false);
        }
    }

    fn var_decl(&mut self, kind: VarKind, decls: Range, visible: bool) {
        let arena = self.arena;
        for decl in arena.declarators(decls) {
            let (pat, init) = (decl.pat, decl.init);
            self.pattern_defaults(pat, visible);
            if !init.is_none() {
                self.expr(init, visible, false);
                if kind == VarKind::Var {
                    self.pattern_writes(pat, visible);
                }
            }
        }
    }

    fn safe_call(&mut self, callee: ExprId, args: Range) -> bool {
        let arena = self.arena;
        let callee = self.strip(callee);
        let ExprKind::Member {
            object, property, ..
        } = &arena.expr(callee).kind
        else {
            return false;
        };
        let (object, property) = (*object, *property);
        let MemberProp::Ident(property_atom) = property else {
            return false;
        };
        let arg_ids = arena.expr_items(args);
        if property_atom == self.apply_atom {
            if arg_ids.len() != 2 {
                return false;
            }
            let (first, second) = (arg_ids[0], arg_ids[1]);
            if matches!(arena.expr(first).kind, ExprKind::Spread { .. })
                || matches!(arena.expr(second).kind, ExprKind::Spread { .. })
                || !self.is_args(second)
            {
                return false;
            }
            self.expr(object, true, false);
            self.expr(first, true, false);
            return true;
        }
        if property_atom == self.call_atom {
            let inner = arena.expr(object);
            let ExprKind::Member {
                object: slice_object,
                property: MemberProp::Ident(slice_atom),
                ..
            } = &inner.kind
            else {
                return false;
            };
            if *slice_atom != self.slice_atom || arg_ids.len() != 1 {
                return false;
            }
            let arg = arg_ids[0];
            if matches!(arena.expr(arg).kind, ExprKind::Spread { .. }) || !self.is_args(arg) {
                return false;
            }
            let slice_object = *slice_object;
            self.expr(slice_object, true, false);
            return true;
        }
        false
    }

    fn delete_target(&mut self, id: ExprId, visible: bool) {
        let arena = self.arena;
        let id = self.strip(id);
        match &arena.expr(id).kind {
            ExprKind::Identifier(atom) => {
                if visible && *atom == self.args_atom {
                    self.mapped = true;
                }
            }
            ExprKind::Member {
                object, property, ..
            } => {
                let (object, property) = (*object, *property);
                if visible && self.is_args(object) {
                    self.mapped = true;
                }
                self.expr(object, visible, false);
                if let MemberProp::Expr(key) = property {
                    self.expr(key, visible, false);
                }
            }
            _ => self.expr(id, visible, false),
        }
    }

    fn pattern_defaults(&mut self, pat: PatId, visible: bool) {
        if pat.is_none() {
            return;
        }
        let arena = self.arena;
        match &arena.pat(pat).kind {
            PatKind::Ident(_) => {}
            PatKind::Default { pat, init } => {
                let (inner, init) = (*pat, *init);
                self.pattern_defaults(inner, visible);
                self.expr(init, visible, false);
            }
            PatKind::Rest(inner) => {
                let inner = *inner;
                self.pattern_defaults(inner, visible);
            }
            PatKind::Array { elems } => {
                let elems = *elems;
                for &elem in arena.pat_items(elems) {
                    self.pattern_defaults(elem, visible);
                }
            }
            PatKind::Object { props } => {
                let props = *props;
                for prop in arena.pat_props(props) {
                    match prop {
                        PatProp::KeyValue { key, value } => {
                            let (key, value) = (*key, *value);
                            self.prop_key(key, visible);
                            self.pattern_defaults(value, visible);
                        }
                        PatProp::Shorthand { init, .. } => {
                            let init = *init;
                            if !init.is_none() {
                                self.expr(init, visible, false);
                            }
                        }
                        PatProp::Rest(inner) => {
                            let inner = *inner;
                            self.pattern_defaults(inner, visible);
                        }
                    }
                }
            }
        }
    }

    fn pattern_writes(&mut self, pat: PatId, visible: bool) {
        if pat.is_none() {
            return;
        }
        let arena = self.arena;
        match &arena.pat(pat).kind {
            PatKind::Ident(atom) => {
                if self.is_param(*atom) {
                    self.mapped = true;
                }
            }
            PatKind::Default { pat, init } => {
                let (inner, init) = (*pat, *init);
                self.pattern_writes(inner, visible);
                self.expr(init, visible, false);
            }
            PatKind::Rest(inner) => {
                let inner = *inner;
                self.pattern_writes(inner, visible);
            }
            PatKind::Array { elems } => {
                let elems = *elems;
                for &elem in arena.pat_items(elems) {
                    self.pattern_writes(elem, visible);
                }
            }
            PatKind::Object { props } => {
                let props = *props;
                for prop in arena.pat_props(props) {
                    match prop {
                        PatProp::KeyValue { key, value } => {
                            let (key, value) = (*key, *value);
                            self.prop_key(key, visible);
                            self.pattern_writes(value, visible);
                        }
                        PatProp::Shorthand { name, init } => {
                            let (name, init) = (*name, *init);
                            if self.is_param(name) {
                                self.mapped = true;
                            }
                            if !init.is_none() {
                                self.expr(init, visible, false);
                            }
                        }
                        PatProp::Rest(inner) => {
                            let inner = *inner;
                            self.pattern_writes(inner, visible);
                        }
                    }
                }
            }
        }
    }

    fn class(&mut self, id: ClassId, visible: bool) {
        let arena = self.arena;
        let Some(class) = arena.classes.get(id.0 as usize) else {
            return;
        };
        let (heritage, elems) = (class.heritage, class.elems);
        if !heritage.is_none() {
            self.expr(heritage, visible, false);
        }
        for elem in arena.class_elems(elems) {
            match elem {
                ClassElementAst::Method { key, func, .. } => {
                    let (key, func) = (*key, *func);
                    self.prop_key(key, visible);
                    self.nested_function(func, visible);
                }
                ClassElementAst::Field { key, value, .. } => {
                    let (key, value) = (*key, *value);
                    self.prop_key(key, visible);
                    self.expr(value, false, false);
                }
                ClassElementAst::StaticBlock { body, .. } => {
                    let body = *body;
                    for &stmt in arena.stmt_items(body) {
                        self.stmt(stmt, false);
                    }
                }
            }
        }
    }

    fn expr(&mut self, id: ExprId, visible: bool, write: bool) {
        if id.is_none() {
            return;
        }
        let arena = self.arena;
        match &arena.expr(id).kind {
            ExprKind::Number(_)
            | ExprKind::BigInt(_)
            | ExprKind::String(_)
            | ExprKind::RegExp { .. }
            | ExprKind::Boolean(_)
            | ExprKind::Null
            | ExprKind::This
            | ExprKind::Super
            | ExprKind::MetaProperty { .. }
            | ExprKind::PrivateName(_) => {}
            ExprKind::Identifier(atom) => {
                let atom = *atom;
                if write {
                    self.note_write(atom, visible);
                } else if visible && atom == self.args_atom {
                    self.mapped = true;
                }
            }
            ExprKind::Paren { inner } => {
                let inner = *inner;
                self.expr(inner, visible, write);
            }
            ExprKind::Assign { target, value, .. } => {
                let (target, value) = (*target, *value);
                self.expr(target, visible, true);
                self.expr(value, visible, false);
            }
            ExprKind::Update { arg, .. } => {
                let arg = *arg;
                self.expr(arg, visible, true);
            }
            ExprKind::Unary { op, arg } => {
                let arg = *arg;
                if *op == UnaryOp::Delete {
                    self.delete_target(arg, visible);
                } else {
                    self.expr(arg, visible, false);
                }
            }
            ExprKind::Binary { left, right, .. } | ExprKind::Logical { left, right, .. } => {
                let (left, right) = (*left, *right);
                self.expr(left, visible, false);
                self.expr(right, visible, false);
            }
            ExprKind::Conditional {
                test,
                consequent,
                alternate,
            } => {
                let (test, consequent, alternate) = (*test, *consequent, *alternate);
                self.expr(test, visible, false);
                self.expr(consequent, visible, false);
                self.expr(alternate, visible, false);
            }
            ExprKind::Sequence { items } => {
                let items = *items;
                for &item in arena.expr_items(items) {
                    self.expr(item, visible, false);
                }
            }
            ExprKind::Array { elems } => {
                let elems = *elems;
                for elem in arena.array_elems(elems) {
                    if let ArrayElem::Expr(id) = elem {
                        let id = *id;
                        self.expr(id, visible, write);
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
                            self.prop_key(key, visible);
                            self.expr(value, visible, write);
                        }
                        PropAst::Method { key, func, .. } => {
                            let (key, func) = (*key, *func);
                            self.prop_key(key, visible);
                            self.nested_function(func, visible);
                        }
                        PropAst::Spread { arg } => {
                            let arg = *arg;
                            self.expr(arg, visible, write);
                        }
                        PropAst::CoverInitialized { name, init } => {
                            let (name, init) = (*name, *init);
                            if write {
                                self.note_write(name, visible);
                            }
                            self.expr(init, visible, false);
                        }
                    }
                }
            }
            ExprKind::Spread { arg } => {
                let arg = *arg;
                self.expr(arg, visible, write);
            }
            ExprKind::Member {
                object, property, ..
            } => {
                let (object, property) = (*object, *property);
                if write {
                    if visible && self.is_args(object) {
                        self.mapped = true;
                    }
                    self.expr(object, visible, false);
                    if let MemberProp::Expr(key) = property {
                        self.expr(key, visible, false);
                    }
                } else if visible && self.is_args(object) {
                    match property {
                        MemberProp::Ident(atom) if atom == self.length_atom => {}
                        MemberProp::Expr(key) => self.expr(key, visible, false),
                        _ => self.mapped = true,
                    }
                } else {
                    self.expr(object, visible, false);
                    if let MemberProp::Expr(key) = property {
                        self.expr(key, visible, false);
                    }
                }
            }
            ExprKind::Call { callee, args, .. } => {
                let (callee, args) = (*callee, *args);
                if visible && self.safe_call(callee, args) {
                    return;
                }
                self.expr(callee, visible, false);
                for &arg in arena.expr_items(args) {
                    self.expr(arg, visible, false);
                }
            }
            ExprKind::New { callee, args } => {
                let (callee, args) = (*callee, *args);
                self.expr(callee, visible, false);
                for &arg in arena.expr_items(args) {
                    self.expr(arg, visible, false);
                }
            }
            ExprKind::Template { parts } => {
                let parts = *parts;
                self.template(parts, visible);
            }
            ExprKind::TaggedTemplate { tag, parts } => {
                let (tag, parts) = (*tag, *parts);
                self.expr(tag, visible, false);
                self.template(parts, visible);
            }
            ExprKind::Yield { arg, .. } => {
                let arg = *arg;
                if !arg.is_none() {
                    self.expr(arg, visible, false);
                }
            }
            ExprKind::Await { arg } => {
                let arg = *arg;
                self.expr(arg, visible, false);
            }
            ExprKind::ImportCall { args } => {
                let args = *args;
                for &arg in arena.expr_items(args) {
                    self.expr(arg, visible, false);
                }
            }
            ExprKind::Function(func) | ExprKind::Arrow(func) => {
                let func = *func;
                self.nested_function(func, visible);
            }
            ExprKind::Class(class) => {
                let class = *class;
                self.class(class, visible);
            }
        }
    }

    fn stmt(&mut self, id: StmtId, visible: bool) {
        if id.is_none() {
            return;
        }
        let arena = self.arena;
        match &arena.stmt(id).kind {
            StmtKind::Block { body } => {
                let body = *body;
                for &stmt in arena.stmt_items(body) {
                    self.stmt(stmt, visible);
                }
            }
            StmtKind::Empty | StmtKind::Break { .. } | StmtKind::Continue { .. } => {}
            StmtKind::Debugger => {}
            StmtKind::Expr { expr } => {
                let expr = *expr;
                self.expr(expr, visible, false);
            }
            StmtKind::VarDecl { kind, decls } => {
                let (kind, decls) = (*kind, *decls);
                self.var_decl(kind, decls, visible);
            }
            StmtKind::If {
                test,
                consequent,
                alternate,
            } => {
                let (test, consequent, alternate) = (*test, *consequent, *alternate);
                self.expr(test, visible, false);
                self.stmt(consequent, visible);
                if !alternate.is_none() {
                    self.stmt(alternate, visible);
                }
            }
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
                        self.expr(expr, visible, false);
                    }
                    ForInit::Var(kind, decls) => {
                        let (kind, decls) = (*kind, *decls);
                        self.var_decl(kind, decls, visible);
                    }
                }
                if !test.is_none() {
                    self.expr(test, visible, false);
                }
                if !update.is_none() {
                    self.expr(update, visible, false);
                }
                self.stmt(body, visible);
            }
            StmtKind::ForIn { left, right, body }
            | StmtKind::ForOf {
                left, right, body, ..
            } => {
                let (right, body) = (*right, *body);
                self.expr(right, visible, false);
                match left {
                    ForHead::Expr(expr) => {
                        let expr = *expr;
                        self.expr(expr, visible, true);
                    }
                    ForHead::Var(kind, decls) => {
                        let (kind, decls) = (*kind, *decls);
                        for decl in arena.declarators(decls) {
                            let pat = decl.pat;
                            self.pattern_defaults(pat, visible);
                            if kind == VarKind::Var {
                                self.pattern_writes(pat, visible);
                            }
                        }
                    }
                }
                self.stmt(body, visible);
            }
            StmtKind::While { test, body } => {
                let (test, body) = (*test, *body);
                self.expr(test, visible, false);
                self.stmt(body, visible);
            }
            StmtKind::DoWhile { body, test } => {
                let (body, test) = (*body, *test);
                self.stmt(body, visible);
                self.expr(test, visible, false);
            }
            StmtKind::Switch {
                discriminant,
                cases,
            } => {
                let (discriminant, cases) = (*discriminant, *cases);
                self.expr(discriminant, visible, false);
                for case in arena.cases(cases) {
                    let (test, consequent) = (case.test, case.consequent);
                    if !test.is_none() {
                        self.expr(test, visible, false);
                    }
                    for &stmt in arena.stmt_items(consequent) {
                        self.stmt(stmt, visible);
                    }
                }
            }
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => {
                let (block, finalizer) = (*block, *finalizer);
                self.stmt(block, visible);
                if let Some(clause) = handler {
                    let (param, body) = (clause.param, clause.body);
                    self.pattern_defaults(param, visible);
                    self.stmt(body, visible);
                }
                if !finalizer.is_none() {
                    self.stmt(finalizer, visible);
                }
            }
            StmtKind::Throw { arg } | StmtKind::Return { arg } => {
                let arg = *arg;
                if !arg.is_none() {
                    self.expr(arg, visible, false);
                }
            }
            StmtKind::With { object, body } => {
                let (object, body) = (*object, *body);
                self.mapped = true;
                self.expr(object, visible, false);
                self.stmt(body, false);
            }
            StmtKind::Labeled { body, .. } => {
                let body = *body;
                self.stmt(body, visible);
            }
            StmtKind::FunctionDecl { func } => {
                let func = *func;
                self.nested_function(func, visible);
            }
            StmtKind::ClassDecl { class } => {
                let class = *class;
                self.class(class, visible);
            }
        }
    }
}
