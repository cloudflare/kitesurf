// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Decides how a function gets its `arguments`: from its registers, as an object, or as an object
//! that shares its elements with the parameters.

use super::ParamPlan;
use crate::atom::Atom;
use crate::compiler::emit::Compiler;
use crate::compiler::expr::unwrap_paren;
use crate::parser::PError as JsError;
use crate::parser::ast::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ArgumentsUse {
    /// Something may change a parameter, change the object, or keep it. A sloppy function has to
    /// connect the two.
    Mapped,
    Object,
    /// Reads `arguments` only through non-optional `arguments.length` in the function itself,
    /// with no declarations or mutations, so the caller's argument count is all it needs.
    LengthOnly,
    /// Reads `arguments` only via non-optional `arguments.length` and `arguments[key]` in the
    /// function itself, with unmodified parameters and no declarations or other uses.
    Indexed,
    /// Every use is `x.apply(y, arguments)` in the function itself, and the parameters keep
    /// their values, so the registers always hold what the object would.
    Applied,
}

impl Compiler<'_> {
    pub(super) fn arguments_use(
        &mut self,
        fn_id: FnId,
        plans: &[ParamPlan],
    ) -> Result<ArgumentsUse, JsError> {
        let arena = self.arena;
        let Some(params) = simple_names(arena, plans) else {
            return Ok(ArgumentsUse::Object);
        };
        let Some(func) = arena.functions.get(fn_id.0 as usize) else {
            return Ok(ArgumentsUse::Object);
        };
        let length_atom = self.atoms.intern("length");
        let apply_atom = self.atoms.intern("apply");
        let call_atom = self.atoms.intern("call");
        let slice_atom = self.atoms.intern("slice");
        let scan = Scan {
            compiler: self,
            arena,
            params: &params,
            args_atom: self.atom_arguments,
            length_atom,
            apply_atom,
            call_atom,
            slice_atom,
            param_written: false,
            unsafe_args: false,
            declared_args: false,
            applied: false,
            length_read: false,
            indexed_read: false,
            iterated: false,
            read: false,
            nested: 0,
        };
        scan.run(func)
    }

    /// Returns the `CreateArguments` payload of a mapped object, `(const_index << 1) | 1`, or 0
    /// when there is no parameter to map.
    pub(super) fn arguments_map_payload(&mut self, plans: &[ParamPlan]) -> Result<u32, JsError> {
        let params = simple_names(self.arena, plans).unwrap_or_default();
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
        Ok((index << 1) | 1)
    }
}

fn simple_names(arena: &AstArena, plans: &[ParamPlan]) -> Option<Vec<Atom>> {
    let name = |plan: &ParamPlan| match arena.pat(plan.pat).kind {
        PatKind::Ident(atom) => Some(atom),
        _ => None,
    };
    plans.iter().map(name).collect()
}

struct Scan<'a, 'b> {
    compiler: &'a Compiler<'b>,
    arena: &'b AstArena,
    params: &'a [Atom],
    args_atom: Atom,
    length_atom: Atom,
    apply_atom: Atom,
    call_atom: Atom,
    slice_atom: Atom,
    param_written: bool,
    unsafe_args: bool,
    declared_args: bool,
    applied: bool,
    length_read: bool,
    indexed_read: bool,
    iterated: bool,
    /// Reads the object in a way that works the same whether it is mapped or not, but does not
    /// work without one.
    read: bool,
    /// Counts the functions and classes around the current node, because the registers belong to
    /// the scanned function alone.
    nested: u32,
}

impl Scan<'_, '_> {
    fn run(mut self, func: &FunctionAst) -> Result<ArgumentsUse, JsError> {
        if self.is_param(self.args_atom) || func.name == Some(self.args_atom) {
            self.declared_args = true;
        }
        self.function(func, true)?;
        if !self.unsafe_args && !self.declared_args && !self.read && !self.applied {
            if self.length_read && !self.indexed_read && !self.iterated {
                return Ok(ArgumentsUse::LengthOnly);
            }
            if (self.indexed_read || (self.iterated && self.length_read)) && !self.param_written {
                return Ok(ArgumentsUse::Indexed);
            }
        }
        let mapped = self.param_written || self.unsafe_args;
        let needs_object = self.read
            || self.length_read
            || self.indexed_read
            || (self.declared_args && self.iterated);
        Ok(match (mapped, needs_object) {
            (true, _) => ArgumentsUse::Mapped,
            (false, true) => ArgumentsUse::Object,
            (false, false) => ArgumentsUse::Applied,
        })
    }

    fn is_param(&self, atom: Atom) -> bool {
        self.params.contains(&atom)
    }

    fn is_args(&self, id: ExprId) -> bool {
        matches!(&self.arena.expr(unwrap_paren(self.arena, id)).kind,
            ExprKind::Identifier(atom) if *atom == self.args_atom)
    }

    fn strip(&self, id: ExprId) -> ExprId {
        unwrap_paren(self.arena, id)
    }

    fn note_write(&mut self, atom: Atom, visible: bool) {
        if self.is_param(atom) {
            self.param_written = true;
        }
        if visible && atom == self.args_atom {
            self.unsafe_args = true;
        }
    }

    fn note_decl(&mut self, atom: Atom, visible: bool) {
        if visible && atom == self.args_atom {
            self.declared_args = true;
        }
    }

    fn pattern_declares(&mut self, pat: PatId, visible: bool) -> Result<(), JsError> {
        if pat.is_none() {
            return Ok(());
        }
        let _guard = crate::nesting::guard()?;
        let arena = self.arena;
        match &arena.pat(pat).kind {
            PatKind::Ident(atom) => self.note_decl(*atom, visible),
            PatKind::Default { pat, .. } | PatKind::Rest(pat) => {
                let inner = *pat;
                self.pattern_declares(inner, visible)?;
            }
            PatKind::Array { elems } => {
                let elems = *elems;
                for &elem in arena.pat_items(elems) {
                    self.pattern_declares(elem, visible)?;
                }
            }
            PatKind::Object { props } => {
                let props = *props;
                for prop in arena.pat_props(props) {
                    match prop {
                        PatProp::KeyValue { value, .. } => {
                            self.pattern_declares(*value, visible)?
                        }
                        PatProp::Shorthand { name, .. } => self.note_decl(*name, visible),
                        PatProp::Rest(inner) => self.pattern_declares(*inner, visible)?,
                    }
                }
            }
        }
        Ok(())
    }

    fn function(&mut self, func: &FunctionAst, visible: bool) -> Result<(), JsError> {
        let _guard = crate::nesting::guard()?;
        if func.has_direct_eval {
            self.unsafe_args = true;
        }
        if func.name.is_some_and(|name| self.is_param(name)) {
            self.param_written = true;
        }
        let arena = self.arena;
        for &pat in arena.pat_items(func.params) {
            self.pattern_defaults(pat, visible)?;
        }
        match func.body(arena) {
            FunctionBody::Preparsed { free_refs, no_refs } => {
                // A skipped function has no statements to look at, only the names it takes from
                // outside. It may read `arguments` or write a parameter, so assume the slow form.
                if no_refs || free_refs.iter().any(|&atom| self.is_param(atom)) {
                    self.param_written = true;
                }
                if visible
                    && (no_refs || func.mentions_arguments || free_refs.contains(&self.args_atom))
                {
                    self.unsafe_args = true;
                }
            }
            FunctionBody::Stmts { stmts, .. } => {
                for &stmt in stmts {
                    self.stmt(stmt, visible)?;
                }
            }
            FunctionBody::Expr(expr_body) => {
                self.expr(expr_body, visible, false)?;
            }
        }
        Ok(())
    }

    fn nested_function(&mut self, id: FnId, visible: bool) -> Result<(), JsError> {
        let _guard = crate::nesting::guard()?;
        let arena = self.arena;
        let Some(func) = arena.functions.get(id.0 as usize) else {
            return Ok(());
        };
        let nested_visible = visible && func.is_arrow;
        self.nested += 1;
        self.function(func, nested_visible)?;
        self.nested -= 1;
        Ok(())
    }

    fn template(&mut self, parts: Range, visible: bool) -> Result<(), JsError> {
        let arena = self.arena;
        for part in arena.template_parts(parts) {
            if let TemplatePart::Expr(id) = part {
                let id = *id;
                self.expr(id, visible, false)?;
            }
        }
        Ok(())
    }

    fn prop_key(&mut self, key: PropKey, visible: bool) -> Result<(), JsError> {
        if let PropKey::Computed(expr) = key {
            self.expr(expr, visible, false)?;
        }
        Ok(())
    }

    fn var_decl(&mut self, kind: VarKind, decls: Range, visible: bool) -> Result<(), JsError> {
        let arena = self.arena;
        for decl in arena.declarators(decls) {
            let (pat, init) = (decl.pat, decl.init);
            self.pattern_declares(pat, visible)?;
            self.pattern_defaults(pat, visible)?;
            if !init.is_none() {
                self.expr(init, visible, false)?;
                if kind == VarKind::Var {
                    self.pattern_writes(pat, visible)?;
                }
            }
        }
        Ok(())
    }

    #[optimize(size)]
    fn safe_call(&mut self, call: ExprId, callee: ExprId, args: Range) -> Result<bool, JsError> {
        let arena = self.arena;
        let callee = self.strip(callee);
        let ExprKind::Member {
            object, property, ..
        } = &arena.expr(callee).kind
        else {
            return Ok(false);
        };
        let (object, property) = (*object, *property);
        let MemberProp::Ident(property_atom) = property else {
            return Ok(false);
        };
        let arg_ids = arena.expr_items(args);
        if property_atom == self.apply_atom {
            if arg_ids.len() != 2 {
                return Ok(false);
            }
            let (first, second) = (arg_ids[0], arg_ids[1]);
            if matches!(arena.expr(first).kind, ExprKind::Spread { .. })
                || matches!(arena.expr(second).kind, ExprKind::Spread { .. })
                || !self.is_args(second)
            {
                return Ok(false);
            }
            // An optional chain is compiled elsewhere, and `super.apply` is not a method call.
            // Those get an object, like everything that `applied_arguments` refuses.
            self.read |= self.nested > 0
                || !self.compiler.is_method_call(callee)
                || self.compiler.chain_needs_optional(call);
            self.expr(object, true, false)?;
            self.expr(first, true, false)?;
            self.applied = true;
            return Ok(true);
        }
        if property_atom == self.call_atom {
            let ExprKind::Member {
                object: slice_object,
                property: MemberProp::Ident(slice_atom),
                ..
            } = &arena.expr(object).kind
            else {
                return Ok(false);
            };
            if *slice_atom != self.slice_atom || arg_ids.len() != 1 {
                return Ok(false);
            }
            let arg = arg_ids[0];
            if matches!(arena.expr(arg).kind, ExprKind::Spread { .. }) || !self.is_args(arg) {
                return Ok(false);
            }
            let slice_object = *slice_object;
            self.read = true;
            self.expr(slice_object, true, false)?;
            return Ok(true);
        }
        Ok(false)
    }

    fn delete_target(&mut self, id: ExprId, visible: bool) -> Result<(), JsError> {
        let arena = self.arena;
        let id = self.strip(id);
        match &arena.expr(id).kind {
            ExprKind::Identifier(atom) => {
                if visible && *atom == self.args_atom {
                    self.unsafe_args = true;
                }
                return Ok(());
            }
            ExprKind::Member {
                object, property, ..
            } => {
                let (object, property) = (*object, *property);
                if visible && self.is_args(object) {
                    self.unsafe_args = true;
                }
                self.expr(object, visible, false)?;
                if let MemberProp::Expr(key) = property {
                    self.expr(key, visible, false)?;
                }
            }
            _ => self.expr(id, visible, false)?,
        }
        Ok(())
    }

    #[optimize(size)]
    fn pattern_defaults(&mut self, pat: PatId, visible: bool) -> Result<(), JsError> {
        if pat.is_none() {
            return Ok(());
        }
        let _guard = crate::nesting::guard()?;
        let arena = self.arena;
        match &arena.pat(pat).kind {
            PatKind::Ident(_) => {}
            PatKind::Default { pat, init } => {
                let (inner, init) = (*pat, *init);
                self.pattern_defaults(inner, visible)?;
                self.expr(init, visible, false)?;
            }
            PatKind::Rest(inner) => {
                let inner = *inner;
                self.pattern_defaults(inner, visible)?;
            }
            PatKind::Array { elems } => {
                let elems = *elems;
                for &elem in arena.pat_items(elems) {
                    self.pattern_defaults(elem, visible)?;
                }
            }
            PatKind::Object { props } => {
                let props = *props;
                for prop in arena.pat_props(props) {
                    match prop {
                        PatProp::KeyValue { key, value } => {
                            let (key, value) = (*key, *value);
                            self.prop_key(key, visible)?;
                            self.pattern_defaults(value, visible)?;
                        }
                        PatProp::Shorthand { init, .. } => {
                            let init = *init;
                            if !init.is_none() {
                                self.expr(init, visible, false)?;
                            }
                        }
                        PatProp::Rest(inner) => {
                            let inner = *inner;
                            self.pattern_defaults(inner, visible)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    #[optimize(size)]
    fn pattern_writes(&mut self, pat: PatId, visible: bool) -> Result<(), JsError> {
        if pat.is_none() {
            return Ok(());
        }
        let _guard = crate::nesting::guard()?;
        let arena = self.arena;
        match &arena.pat(pat).kind {
            PatKind::Ident(atom) => self.note_write(*atom, visible),
            PatKind::Default { pat, init } => {
                let (inner, init) = (*pat, *init);
                self.pattern_writes(inner, visible)?;
                self.expr(init, visible, false)?;
            }
            PatKind::Rest(inner) => {
                let inner = *inner;
                self.pattern_writes(inner, visible)?;
            }
            PatKind::Array { elems } => {
                let elems = *elems;
                for &elem in arena.pat_items(elems) {
                    self.pattern_writes(elem, visible)?;
                }
            }
            PatKind::Object { props } => {
                let props = *props;
                for prop in arena.pat_props(props) {
                    match prop {
                        PatProp::KeyValue { key, value } => {
                            let (key, value) = (*key, *value);
                            self.prop_key(key, visible)?;
                            self.pattern_writes(value, visible)?;
                        }
                        PatProp::Shorthand { name, init } => {
                            let (name, init) = (*name, *init);
                            self.note_write(name, visible);
                            if !init.is_none() {
                                self.expr(init, visible, false)?;
                            }
                        }
                        PatProp::Rest(inner) => {
                            let inner = *inner;
                            self.pattern_writes(inner, visible)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn class(&mut self, id: ClassId, visible: bool) -> Result<(), JsError> {
        let _guard = crate::nesting::guard()?;
        let arena = self.arena;
        let Some(class) = arena.classes.get(id.0 as usize) else {
            return Ok(());
        };
        let (heritage, elems) = (class.heritage, class.elems);
        self.nested += 1;
        if !heritage.is_none() {
            self.expr(heritage, visible, false)?;
        }
        for elem in arena.class_elems(elems) {
            match elem {
                ClassElementAst::Method { key, func, .. } => {
                    let (key, func) = (*key, *func);
                    self.prop_key(key, visible)?;
                    self.nested_function(func, visible)?;
                }
                ClassElementAst::Field { key, value, .. } => {
                    let (key, value) = (*key, *value);
                    self.prop_key(key, visible)?;
                    self.expr(value, false, false)?;
                }
                ClassElementAst::StaticBlock { body, .. } => {
                    let body = *body;
                    for &stmt in arena.stmt_items(body) {
                        self.stmt(stmt, false)?;
                    }
                }
            }
        }
        self.nested -= 1;
        Ok(())
    }

    #[optimize(size)]
    fn expr(&mut self, mut id: ExprId, visible: bool, mut write: bool) -> Result<(), JsError> {
        if id.is_none() {
            return Ok(());
        }
        let _guard = crate::nesting::guard()?;
        let arena = self.arena;
        // A sum of thousands of terms is nested as deeply on its left, and the parser accepts it
        // because it does not recurse there either.
        let node = loop {
            if id.is_none() {
                return Ok(());
            }
            match &arena.expr(id).kind {
                ExprKind::Binary { left, right, .. } | ExprKind::Logical { left, right, .. } => {
                    self.expr(*right, visible, false)?;
                    id = *left;
                }
                ExprKind::Conditional {
                    test,
                    consequent,
                    alternate,
                } => {
                    self.expr(*test, visible, false)?;
                    self.expr(*consequent, visible, false)?;
                    write = false;
                    id = *alternate;
                }
                _ => break arena.expr(id),
            }
        };
        match &node.kind {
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
                if write {
                    self.note_write(atom, visible);
                } else if visible && atom == self.args_atom {
                    self.unsafe_args = true;
                }
            }
            ExprKind::Paren { inner } => {
                let inner = *inner;
                self.expr(inner, visible, write)?;
            }
            ExprKind::Assign { target, value, .. } => {
                let (target, value) = (*target, *value);
                self.expr(target, visible, true)?;
                self.expr(value, visible, false)?;
            }
            ExprKind::Update { arg, .. } => {
                let arg = *arg;
                self.expr(arg, visible, true)?;
            }
            ExprKind::Unary { op, arg } => {
                let arg = *arg;
                if *op == UnaryOp::Delete {
                    self.delete_target(arg, visible)?;
                } else {
                    self.expr(arg, visible, false)?;
                }
            }
            ExprKind::Sequence { items } => {
                let items = *items;
                for &item in arena.expr_items(items) {
                    self.expr(item, visible, false)?;
                }
            }
            ExprKind::Array { elems } => {
                let elems = *elems;
                for elem in arena.array_elems(elems) {
                    if let ArrayElem::Expr(id) = elem {
                        let id = *id;
                        self.expr(id, visible, write)?;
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
                            self.prop_key(key, visible)?;
                            self.expr(value, visible, write)?;
                        }
                        PropAst::Method { key, func, .. } => {
                            let (key, func) = (*key, *func);
                            self.prop_key(key, visible)?;
                            self.nested_function(func, visible)?;
                        }
                        PropAst::Spread { arg } => {
                            let arg = *arg;
                            self.expr(arg, visible, write)?;
                        }
                        PropAst::CoverInitialized { name, init } => {
                            let (name, init) = (*name, *init);
                            if write {
                                self.note_write(name, visible);
                            }
                            self.expr(init, visible, false)?;
                        }
                    }
                }
            }
            ExprKind::Spread { arg } => {
                let arg = *arg;
                self.expr(arg, visible, write)?;
            }
            ExprKind::Member {
                object,
                property,
                optional,
            } => {
                let (object, property, optional) = (*object, *property, *optional);
                if write {
                    if visible && self.is_args(object) {
                        self.unsafe_args = true;
                    }
                    self.expr(object, visible, false)?;
                    if let MemberProp::Expr(key) = property {
                        self.expr(key, visible, false)?;
                    }
                } else if visible && self.is_args(object) {
                    match property {
                        MemberProp::Ident(atom) if atom == self.length_atom && !optional => {
                            if self.nested == 0 {
                                self.length_read = true;
                            } else {
                                self.read = true;
                            }
                        }
                        MemberProp::Expr(key) => {
                            if !optional && self.nested == 0 {
                                self.indexed_read = true;
                            } else {
                                self.read = true;
                            }
                            self.expr(key, visible, false)?;
                        }
                        _ => {
                            self.read = true;
                            self.unsafe_args = true;
                        }
                    }
                } else {
                    self.expr(object, visible, false)?;
                    if let MemberProp::Expr(key) = property {
                        self.expr(key, visible, false)?;
                    }
                }
            }
            ExprKind::Call { callee, args, .. } => {
                let (callee, args) = (*callee, *args);
                if self.compiler.is_direct_eval_callee(callee) {
                    self.unsafe_args = true;
                }
                if visible && self.safe_call(id, callee, args)? {
                    return Ok(());
                }
                if visible
                    && let ExprKind::Member { object, .. } = &arena.expr(self.strip(callee)).kind
                    && self.is_args(*object)
                {
                    self.read = true;
                }
                self.expr(callee, visible, false)?;
                for &arg in arena.expr_items(args) {
                    self.expr(arg, visible, false)?;
                }
            }
            ExprKind::New { callee, args } => {
                let (callee, args) = (*callee, *args);
                self.expr(callee, visible, false)?;
                for &arg in arena.expr_items(args) {
                    self.expr(arg, visible, false)?;
                }
            }
            ExprKind::Template { parts } => {
                let parts = *parts;
                self.template(parts, visible)?;
            }
            ExprKind::TaggedTemplate { tag, parts } => {
                let (tag, parts) = (*tag, *parts);
                self.expr(tag, visible, false)?;
                self.template(parts, visible)?;
            }
            ExprKind::Yield { arg, .. } => {
                let arg = *arg;
                if !arg.is_none() {
                    self.expr(arg, visible, false)?;
                }
            }
            ExprKind::Await { arg } => {
                let arg = *arg;
                self.expr(arg, visible, false)?;
            }
            ExprKind::ImportCall { args } => {
                let args = *args;
                for &arg in arena.expr_items(args) {
                    self.expr(arg, visible, false)?;
                }
            }
            ExprKind::Function(func) | ExprKind::Arrow(func) => {
                let func = *func;
                self.nested_function(func, visible)?;
            }
            ExprKind::Class(class) => {
                let class = *class;
                self.class(class, visible)?;
            }
        }
        Ok(())
    }

    #[optimize(size)]
    fn stmt(&mut self, id: StmtId, visible: bool) -> Result<(), JsError> {
        if id.is_none() {
            return Ok(());
        }
        let _guard = crate::nesting::guard()?;
        let arena = self.arena;
        match &arena.stmt(id).kind {
            StmtKind::Block { body } => {
                let body = *body;
                for &stmt in arena.stmt_items(body) {
                    self.stmt(stmt, visible)?;
                }
            }
            StmtKind::Empty | StmtKind::Break { .. } | StmtKind::Continue { .. } => {}
            StmtKind::Debugger => {}
            StmtKind::Expr { expr } => {
                let expr = *expr;
                self.expr(expr, visible, false)?;
            }
            StmtKind::VarDecl { kind, decls } => {
                let (kind, decls) = (*kind, *decls);
                self.var_decl(kind, decls, visible)?;
            }
            StmtKind::If {
                test,
                consequent,
                alternate,
            } => {
                let mut test = *test;
                let mut consequent = *consequent;
                let mut alternate = *alternate;
                loop {
                    self.expr(test, visible, false)?;
                    self.stmt(consequent, visible)?;
                    if alternate.is_none() {
                        return Ok(());
                    }
                    let (next_test, next_consequent, next_alternate) =
                        match &arena.stmt(alternate).kind {
                            StmtKind::If {
                                test,
                                consequent,
                                alternate,
                            } => (*test, *consequent, *alternate),
                            _ => return self.stmt(alternate, visible),
                        };
                    test = next_test;
                    consequent = next_consequent;
                    alternate = next_alternate;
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
                        self.expr(expr, visible, false)?;
                    }
                    ForInit::Var(kind, decls) => {
                        let (kind, decls) = (*kind, *decls);
                        self.var_decl(kind, decls, visible)?;
                    }
                }
                if !test.is_none() {
                    self.expr(test, visible, false)?;
                }
                if !update.is_none() {
                    self.expr(update, visible, false)?;
                }
                self.stmt(body, visible)?;
            }
            StmtKind::ForIn { left, right, body } => {
                let (right, body) = (*right, *body);
                self.expr(right, visible, false)?;
                match left {
                    ForHead::Expr(expr) => {
                        let expr = *expr;
                        self.expr(expr, visible, true)?;
                    }
                    ForHead::Var(kind, decls) => {
                        let (kind, decls) = (*kind, *decls);
                        for decl in arena.declarators(decls) {
                            let pat = decl.pat;
                            self.pattern_declares(pat, visible)?;
                            self.pattern_defaults(pat, visible)?;
                            if kind == VarKind::Var {
                                self.pattern_writes(pat, visible)?;
                            }
                        }
                    }
                }
                self.stmt(body, visible)?;
            }
            StmtKind::ForOf {
                is_await,
                left,
                right,
                body,
            } => {
                let (is_await, right, body) = (*is_await, *right, *body);
                if !is_await && visible && self.nested == 0 && self.is_args(right) {
                    self.iterated = true;
                } else {
                    self.expr(right, visible, false)?;
                }
                match left {
                    ForHead::Expr(expr) => {
                        let expr = *expr;
                        self.expr(expr, visible, true)?;
                    }
                    ForHead::Var(kind, decls) => {
                        let (kind, decls) = (*kind, *decls);
                        for decl in arena.declarators(decls) {
                            let pat = decl.pat;
                            self.pattern_declares(pat, visible)?;
                            self.pattern_defaults(pat, visible)?;
                            if kind == VarKind::Var {
                                self.pattern_writes(pat, visible)?;
                            }
                        }
                    }
                }
                self.stmt(body, visible)?;
            }
            StmtKind::While { test, body } => {
                let (test, body) = (*test, *body);
                self.expr(test, visible, false)?;
                self.stmt(body, visible)?;
            }
            StmtKind::DoWhile { body, test } => {
                let (body, test) = (*body, *test);
                self.stmt(body, visible)?;
                self.expr(test, visible, false)?;
            }
            StmtKind::Switch {
                discriminant,
                cases,
            } => {
                let (discriminant, cases) = (*discriminant, *cases);
                self.expr(discriminant, visible, false)?;
                for case in arena.cases(cases) {
                    let (test, consequent) = (case.test, case.consequent);
                    if !test.is_none() {
                        self.expr(test, visible, false)?;
                    }
                    for &stmt in arena.stmt_items(consequent) {
                        self.stmt(stmt, visible)?;
                    }
                }
            }
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => {
                let (block, finalizer) = (*block, *finalizer);
                self.stmt(block, visible)?;
                if let Some(clause) = handler {
                    let (param, body) = (clause.param, clause.body);
                    self.pattern_declares(param, visible)?;
                    self.pattern_defaults(param, visible)?;
                    self.stmt(body, visible)?;
                }
                if !finalizer.is_none() {
                    self.stmt(finalizer, visible)?;
                }
            }
            StmtKind::Throw { arg } | StmtKind::Return { arg } => {
                let arg = *arg;
                if !arg.is_none() {
                    self.expr(arg, visible, false)?;
                }
            }
            StmtKind::With { object, body } => {
                let (object, body) = (*object, *body);
                self.unsafe_args = true;
                self.expr(object, visible, false)?;
                self.stmt(body, false)?;
            }
            StmtKind::Labeled { body, .. } => {
                let body = *body;
                self.stmt(body, visible)?;
            }
            StmtKind::FunctionDecl { func } => {
                let func = *func;
                if let Some(name) = arena.functions[func.0 as usize].name {
                    self.note_write(name, visible);
                    self.note_decl(name, visible);
                }
                self.nested_function(func, visible)?;
            }
            StmtKind::ClassDecl { class } => {
                let class = *class;
                if let Some(name) = arena.classes.get(class.0 as usize).and_then(|c| c.name) {
                    self.note_decl(name, visible);
                }
                self.class(class, visible)?;
            }
        }
        Ok(())
    }
}
