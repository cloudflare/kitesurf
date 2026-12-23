// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Decides how a function gets its `arguments`: from its registers, as an object, or as an object
//! that shares its elements with the parameters.

use super::ParamPlan;
use crate::atom::Atom;
use crate::compiler::emit::Compiler;
use crate::parser::PError as JsError;
use crate::parser::ast::visit::{
    AstVisitor, walk_class_element, walk_expr, walk_function, walk_prop, walk_prop_key, walk_stmt,
};
use crate::parser::ast::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ArgumentsUse {
    /// Something may change a parameter, change the object, or keep it. A sloppy function has to
    /// connect the two.
    Mapped,
    Object,
    /// Every use is `x.apply(y, arguments)` in the function itself, and the parameters keep
    /// their values, so the registers always hold what the object would.
    Applied,
}

impl Compiler<'_> {
    pub(super) fn arguments_use(&mut self, fn_id: FnId, plans: &[ParamPlan]) -> ArgumentsUse {
        let arena = self.arena;
        let Some(params) = simple_names(arena, plans) else {
            return ArgumentsUse::Object;
        };
        if arena.functions.get(fn_id.0 as usize).is_none() {
            return ArgumentsUse::Object;
        }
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
            mapped: false,
            read: false,
            nested: 0,
            top_level: true,
            visible: true,
            write: false,
        };
        scan.run(fn_id)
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
    mapped: bool,
    /// Reads the object in a way that works the same whether it is mapped or not, but does not
    /// work without one.
    read: bool,
    /// Counts the functions and classes around the current node, because the registers belong to
    /// the scanned function alone.
    nested: u32,
    /// Set for the scanned function, which is the only function that is not nested.
    top_level: bool,
    /// Whether the current node can see the scanned function's `arguments` and parameters.
    visible: bool,
    /// Whether the current expression is an assignment target.
    write: bool,
}

impl Scan<'_, '_> {
    fn run(mut self, fn_id: FnId) -> ArgumentsUse {
        let arena = self.arena;
        self.visit_function(arena, fn_id);
        match (self.mapped, self.read) {
            (true, _) => ArgumentsUse::Mapped,
            (false, true) => ArgumentsUse::Object,
            (false, false) => ArgumentsUse::Applied,
        }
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

    fn note_write(&mut self, atom: Atom) {
        if self.is_param(atom) || (self.visible && atom == self.args_atom) {
            self.mapped = true;
        }
    }

    fn expr_with(&mut self, arena: &AstArena, id: ExprId, write: bool) {
        let saved = std::mem::replace(&mut self.write, write);
        self.visit_expr(arena, id);
        self.write = saved;
    }

    fn note_pattern_names(&mut self, arena: &AstArena, id: PatId) {
        if id.is_none() {
            return;
        }
        match &arena.pat(id).kind {
            PatKind::Ident(atom) => self.note_write(*atom),
            PatKind::Default { pat, .. } | PatKind::Rest(pat) => {
                self.note_pattern_names(arena, *pat);
            }
            PatKind::Array { elems } => {
                for &elem in arena.pat_items(*elems) {
                    self.note_pattern_names(arena, elem);
                }
            }
            PatKind::Object { props } => {
                for prop in arena.pat_props(*props) {
                    match prop {
                        PatProp::KeyValue { value, .. } => self.note_pattern_names(arena, *value),
                        PatProp::Shorthand { name, .. } => self.note_write(*name),
                        PatProp::Rest(inner) => self.note_pattern_names(arena, *inner),
                    }
                }
            }
        }
    }

    fn var_decl(&mut self, arena: &AstArena, kind: VarKind, decls: Range) {
        for decl in arena.declarators(decls) {
            let (pat, init) = (decl.pat, decl.init);
            self.visit_pat(arena, pat);
            if !init.is_none() {
                self.expr_with(arena, init, false);
                if kind == VarKind::Var {
                    self.note_pattern_names(arena, pat);
                }
            }
        }
    }

    fn for_var(&mut self, arena: &AstArena, kind: VarKind, decls: Range) {
        for decl in arena.declarators(decls) {
            let pat = decl.pat;
            self.visit_pat(arena, pat);
            if kind == VarKind::Var {
                self.note_pattern_names(arena, pat);
            }
        }
    }

    fn visit_object(&mut self, arena: &AstArena, props: Range, write: bool) {
        let saved = std::mem::replace(&mut self.write, write);
        for &prop_id in arena.prop_items(props) {
            let prop = &arena.props[prop_id.0 as usize];
            match prop {
                PropAst::CoverInitialized { name, init } => {
                    let (name, init) = (*name, *init);
                    if write {
                        self.note_write(name);
                    }
                    self.expr_with(arena, init, false);
                }
                _ => walk_prop(self, arena, prop),
            }
        }
        self.write = saved;
    }

    fn delete_target(&mut self, arena: &AstArena, id: ExprId) {
        let id = self.strip(id);
        match &arena.expr(id).kind {
            ExprKind::Identifier(atom) => {
                if self.visible && *atom == self.args_atom {
                    self.mapped = true;
                }
            }
            ExprKind::Member {
                object, property, ..
            } => {
                let (object, property) = (*object, *property);
                if self.visible && self.is_args(object) {
                    self.mapped = true;
                }
                self.expr_with(arena, object, false);
                if let MemberProp::Expr(key) = property {
                    self.expr_with(arena, key, false);
                }
            }
            _ => self.visit_expr(arena, id),
        }
    }

    fn safe_call(&mut self, arena: &AstArena, call: ExprId, callee: ExprId, args: Range) -> bool {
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
            // An optional chain is compiled elsewhere, and `super.apply` is not a method call.
            // Those get an object, like everything that `applied_arguments` refuses.
            self.read |= self.nested > 0
                || !self.compiler.is_method_call(callee)
                || self.compiler.chain_needs_optional(call);
            self.expr_with(arena, object, false);
            self.expr_with(arena, first, false);
            return true;
        }
        if property_atom == self.call_atom {
            let ExprKind::Member {
                object: slice_object,
                property: MemberProp::Ident(slice_atom),
                ..
            } = &arena.expr(object).kind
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
            self.read = true;
            self.expr_with(arena, slice_object, false);
            return true;
        }
        false
    }

    fn visit_member(
        &mut self,
        arena: &AstArena,
        object: ExprId,
        property: MemberProp,
        write: bool,
    ) {
        if self.visible && self.is_args(object) {
            if write {
                self.mapped = true;
            } else {
                self.read = true;
                match property {
                    MemberProp::Ident(atom) if atom == self.length_atom => {}
                    MemberProp::Expr(key) => self.expr_with(arena, key, false),
                    _ => self.mapped = true,
                }
                return;
            }
        }
        self.expr_with(arena, object, false);
        if let MemberProp::Expr(key) = property {
            self.expr_with(arena, key, false);
        }
    }
}

impl AstVisitor for Scan<'_, '_> {
    fn visit_stmt(&mut self, arena: &AstArena, id: StmtId) {
        if id.is_none() {
            return;
        }
        let saved_write = std::mem::replace(&mut self.write, false);
        match &arena.stmt(id).kind {
            StmtKind::VarDecl { kind, decls } => {
                let (kind, decls) = (*kind, *decls);
                self.var_decl(arena, kind, decls);
            }
            StmtKind::With { object, body } => {
                let (object, body) = (*object, *body);
                self.mapped = true;
                self.visit_expr(arena, object);
                let saved = std::mem::replace(&mut self.visible, false);
                self.visit_stmt(arena, body);
                self.visible = saved;
            }
            StmtKind::FunctionDecl { func } => {
                let func = *func;
                if let Some(name) = arena.functions.get(func.0 as usize).and_then(|f| f.name) {
                    self.note_write(name);
                }
                self.visit_function(arena, func);
            }
            _ => walk_stmt(self, arena, id),
        }
        self.write = saved_write;
    }

    fn visit_expr(&mut self, arena: &AstArena, mut id: ExprId) {
        if id.is_none() {
            return;
        }
        let write = std::mem::replace(&mut self.write, false);
        // A sum of thousands of terms is nested as deeply on its left, and the parser accepts it
        // because it does not recurse there either.
        while let ExprKind::Binary { left, right, .. } | ExprKind::Logical { left, right, .. } =
            &arena.expr(id).kind
        {
            let (left, right) = (*left, *right);
            self.visit_expr(arena, right);
            id = left;
        }
        match &arena.expr(id).kind {
            ExprKind::Identifier(atom) => {
                let atom = *atom;
                if write {
                    self.note_write(atom);
                } else if self.visible && atom == self.args_atom {
                    self.mapped = true;
                }
            }
            ExprKind::Paren { inner } => {
                let inner = *inner;
                self.expr_with(arena, inner, write);
            }
            ExprKind::Assign { target, value, .. } => {
                let (target, value) = (*target, *value);
                self.expr_with(arena, target, true);
                self.expr_with(arena, value, false);
            }
            ExprKind::Update { arg, .. } => {
                let arg = *arg;
                self.expr_with(arena, arg, true);
            }
            ExprKind::Unary { op, arg } => {
                let arg = *arg;
                if *op == UnaryOp::Delete {
                    self.delete_target(arena, arg);
                } else {
                    self.visit_expr(arena, arg);
                }
            }
            ExprKind::Member {
                object, property, ..
            } => {
                let (object, property) = (*object, *property);
                self.visit_member(arena, object, property, write);
            }
            ExprKind::Call { callee, args, .. } => {
                let (callee, args) = (*callee, *args);
                if self.compiler.is_direct_eval_callee(callee) {
                    self.mapped = true;
                }
                if !(self.visible && self.safe_call(arena, id, callee, args)) {
                    self.visit_expr(arena, callee);
                    for &arg in arena.expr_items(args) {
                        self.visit_expr(arena, arg);
                    }
                }
            }
            ExprKind::Object { props } => self.visit_object(arena, *props, write),
            ExprKind::Array { .. } | ExprKind::Spread { .. } => {
                let saved = std::mem::replace(&mut self.write, write);
                walk_expr(self, arena, id);
                self.write = saved;
            }
            _ => walk_expr(self, arena, id),
        }
        self.write = write;
    }

    fn visit_function(&mut self, arena: &AstArena, id: FnId) {
        let Some(func) = arena.functions.get(id.0 as usize) else {
            return;
        };
        let top = std::mem::take(&mut self.top_level);
        let (visible, write) = (self.visible, self.write);
        if !top {
            self.nested += 1;
            self.visible = visible && func.is_arrow;
        }
        self.write = false;
        if func.has_direct_eval {
            self.mapped = true;
        }
        if func.name.is_some_and(|name| self.is_param(name)) {
            self.mapped = true;
        }
        walk_function(self, arena, id);
        self.visible = visible;
        self.write = write;
        if !top {
            self.nested -= 1;
        }
    }

    fn visit_class(&mut self, arena: &AstArena, id: ClassId) {
        let Some(class) = arena.classes.get(id.0 as usize) else {
            return;
        };
        let (heritage, elems) = (class.heritage, class.elems);
        let write = std::mem::replace(&mut self.write, false);
        self.nested += 1;
        if !heritage.is_none() {
            self.visit_expr(arena, heritage);
        }
        for elem in arena.class_elems(elems) {
            match elem {
                ClassElementAst::Method { .. } => walk_class_element(self, arena, elem),
                ClassElementAst::Field { key, value, .. } => {
                    self.visit_prop_key(arena, key);
                    let saved = std::mem::replace(&mut self.visible, false);
                    self.visit_expr(arena, *value);
                    self.visible = saved;
                }
                ClassElementAst::StaticBlock { .. } => {
                    let saved = std::mem::replace(&mut self.visible, false);
                    walk_class_element(self, arena, elem);
                    self.visible = saved;
                }
            }
        }
        self.nested -= 1;
        self.write = write;
    }

    fn visit_prop_key(&mut self, arena: &AstArena, key: &PropKey) {
        let saved = std::mem::replace(&mut self.write, false);
        walk_prop_key(self, arena, key);
        self.write = saved;
    }

    fn visit_for_init(&mut self, arena: &AstArena, init: &ForInit) {
        match init {
            ForInit::None => {}
            ForInit::Expr(expr) => self.visit_expr(arena, *expr),
            ForInit::Var(kind, decls) => self.var_decl(arena, *kind, *decls),
        }
    }

    fn visit_for_head(&mut self, arena: &AstArena, head: &ForHead) {
        match head {
            ForHead::Expr(expr) => self.expr_with(arena, *expr, true),
            ForHead::Var(kind, decls) => self.for_var(arena, *kind, *decls),
        }
    }
}
