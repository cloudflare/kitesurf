// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0


use crate::compiler::function::ParamPlan;
use super::walk::{AstScan, scan_class, scan_expr, scan_function, scan_stmt};
use crate::atom::Atom;
use crate::compiler::emit::Compiler;
use crate::compiler::expr::unwrap_paren;
use crate::nesting::NestingGuard;
use crate::parser::PError as JsError;
use crate::small_map::SmallSet;
use crate::parser::ast::*;

pub(crate) enum ArgumentsUse {
impl Compiler<'_> {
    pub(crate) fn arguments_use(
        &mut self,
        fn_id: FnId,
        plans: &[ParamPlan],
    ) -> Result<ArgumentsUse, JsError> {
            return Ok(ArgumentsUse::Object);
            return Ok(ArgumentsUse::Object);
        let length_atom = self.atoms.intern("length");
        let apply_atom = self.atoms.intern("apply");
        let call_atom = self.atoms.intern("call");
        let slice_atom = self.atoms.intern("slice");
        let scan = Scan {
            arena,
            params: &params,
            args_atom: self.atom_arguments,
            length_atom,
            apply_atom,
            call_atom,
            slice_atom,
            branch_depth: 0,
        };
    pub(crate) fn arguments_map_payload(&mut self, plans: &[ParamPlan]) -> Result<u32, JsError> {
        let mut units: Vec<u16> = vec![0; params.len()];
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

struct Scan<'a, 'b> {
    compiler: &'a Compiler<'b>,
    arena: &'b AstArena,
    params: &'a [Atom],
    args_atom: Atom,
    length_atom: Atom,
    apply_atom: Atom,
    call_atom: Atom,
    slice_atom: Atom,
    /// Tracked by the shared walker; this scan does not read it.
    branch_depth: u32,
}

impl Scan<'_, '_> {
    fn run(mut self, func: &FunctionAst) -> Result<ArgumentsUse, JsError> {
        let arena = self.arena;
        scan_function(&mut self, arena, func, true)?;
                return Ok(ArgumentsUse::LengthOnly);
                return Ok(ArgumentsUse::Indexed);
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
        }
        if visible && atom == self.args_atom {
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
            self.expr(object, true, false)?;
            self.expr(first, true, false)?;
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
            self.expr(slice_object, true, false)?;
            return Ok(true);
        }
        Ok(false)
    }
}

impl<'a, 'b> AstScan for Scan<'a, 'b> {
    type Ctx = bool;

    fn deeper(&mut self) -> Result<Option<NestingGuard>, JsError> {
        Ok(Some(crate::nesting::guard()?))
    }

    fn function_guard(&mut self) -> Result<Option<NestingGuard>, JsError> {
        Ok(Some(crate::nesting::guard()?))
    }

    fn class_enter(&mut self) -> Result<Option<NestingGuard>, JsError> {
        let guard = crate::nesting::guard()?;
        self.nested += 1;
        Ok(Some(guard))
    }

    fn class_exit(&mut self) {
        self.nested -= 1;
    }

    fn branch_depth_mut(&mut self) -> &mut u32 {
        &mut self.branch_depth
    }

    fn binary_write(&self, write: bool) -> bool {
        write
    }

    fn expr(&mut self, id: ExprId, ctx: bool, write: bool) -> Result<(), JsError> {
        let arena = self.arena;
        scan_expr(self, arena, id, ctx, write)
    }

    fn stmt(&mut self, id: StmtId, ctx: bool) -> Result<(), JsError> {
        let arena = self.arena;
        scan_stmt(self, arena, id, ctx)
    }

    fn nested_function(&mut self, id: FnId, ctx: bool) -> Result<(), JsError> {
        let _guard = crate::nesting::guard()?;
        let arena = self.arena;
        let Some(func) = arena.functions.get(id.0 as usize) else {
            return Ok(());
        };
        let nested_visible = ctx && func.is_arrow;
        self.nested += 1;
        scan_function(self, arena, func, nested_visible)?;
        self.nested -= 1;
        Ok(())
    }

    fn class(&mut self, id: ClassId, ctx: bool) -> Result<(), JsError> {
        let arena = self.arena;
        scan_class(self, arena, id, ctx)
    }

    fn declare_ident(&mut self, atom: Atom, ctx: bool) {
        self.note_decl(atom, ctx);
    }

    fn write_ident(&mut self, atom: Atom, ctx: bool) {
        self.note_write(atom, ctx);
    }

    fn operand_ident(&mut self, atom: Atom, ctx: bool, write: bool) {
        if write {
            self.note_write(atom, ctx);
        } else if ctx && atom == self.args_atom {
            self.unsafe_args = true;
        }
    }

    fn cover_initialized(
        &mut self,
        name: Atom,
        init: ExprId,
        ctx: bool,
        write: bool,
    ) -> Result<(), JsError> {
        if write {
            self.note_write(name, ctx);
        }
        self.expr(init, ctx, false)
    }

    fn member(
        &mut self,
        object: ExprId,
        property: MemberProp,
        optional: bool,
        write: bool,
        visible: bool,
    ) -> Result<(), JsError> {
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
        Ok(())
    }

    fn call(
        &mut self,
        id: ExprId,
        callee: ExprId,
        args: Range,
        _optional: bool,
        visible: bool,
    ) -> Result<(), JsError> {
        let arena = self.arena;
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
        Ok(())
    }

    fn new_expr(&mut self, callee: ExprId, args: Range, ctx: bool) -> Result<(), JsError> {
        let arena = self.arena;
        self.expr(callee, ctx, false)?;
        for &arg in arena.expr_items(args) {
            self.expr(arg, ctx, false)?;
        }
        Ok(())
    }

    fn delete_target(&mut self, id: ExprId, ctx: bool) -> Result<(), JsError> {
        let arena = self.arena;
        let id = self.strip(id);
        match &arena.expr(id).kind {
            ExprKind::Identifier(atom) => {
                if ctx && *atom == self.args_atom {
                }
                Ok(())
            }
            ExprKind::Member {
                object, property, ..
            } => {
                let (object, property) = (*object, *property);
                if ctx && self.is_args(object) {
                self.expr(object, ctx, false)?;
                if let MemberProp::Expr(key) = property {
                    self.expr(key, ctx, false)?;
                }
                Ok(())
            }
            _ => self.expr(id, ctx, false),
        }
    }

    fn function_prologue(&mut self, func: &FunctionAst, _ctx: bool) {
        if func.has_direct_eval {
            self.unsafe_args = true;
        }
        if func.name.is_some_and(|name| self.is_param(name)) {
            self.param_written = true;
        }
    }

    fn preparsed_body(
        &mut self,
        func: &FunctionAst,
        free_refs: &[Atom],
        no_refs: bool,
        visible: bool,
    ) {
        if no_refs || free_refs.iter().any(|&atom| self.is_param(atom)) {
            self.param_written = true;
        }
        if visible && (no_refs || func.mentions_arguments || free_refs.contains(&self.args_atom)) {
            self.unsafe_args = true;
        }
    }

    fn class_field(&mut self, value: ExprId, _ctx: bool) -> Result<(), JsError> {
        self.expr(value, false, false)
    }

    fn class_static_block(&mut self, body: Range, _ctx: bool) -> Result<(), JsError> {
        let arena = self.arena;
        for &stmt in arena.stmt_items(body) {
            self.stmt(stmt, false)?;
        }
        Ok(())
    }

    fn if_stmt(&mut self, mut id: StmtId, ctx: bool) -> Result<(), JsError> {
        let arena = self.arena;
        loop {
            let (test, consequent, alternate) = match &arena.stmt(id).kind {
                StmtKind::If {
                    test,
                    consequent,
                    alternate,
                } => (*test, *consequent, *alternate),
                _ => return self.stmt(id, ctx),
            };
            self.expr(test, ctx, false)?;
            self.stmt(consequent, ctx)?;
            if alternate.is_none() {
                return Ok(());
            }
            id = alternate;
        }
    }

    fn for_of_right(&mut self, is_await: bool, right: ExprId, ctx: bool) -> Result<(), JsError> {
        if !is_await && ctx && self.nested == 0 && self.is_args(right) {
            self.iterated = true;
            Ok(())
        } else {
            self.expr(right, ctx, false)
        }
    }

    fn with_enter(&mut self, _ctx: bool) -> bool {
        self.unsafe_args = true;
        false
    }

    fn function_decl(&mut self, func: FnId, ctx: bool) -> Result<(), JsError> {
        let arena = self.arena;
        if let Some(name) = arena.functions[func.0 as usize].name {
            self.note_write(name, ctx);
            self.note_decl(name, ctx);
        }
        self.nested_function(func, ctx)
    }

    fn class_decl(&mut self, class: ClassId, ctx: bool) -> Result<(), JsError> {
        let arena = self.arena;
        if let Some(name) = arena.classes.get(class.0 as usize).and_then(|c| c.name) {
            self.note_decl(name, ctx);
        }
        self.class(class, ctx)
    }
}
