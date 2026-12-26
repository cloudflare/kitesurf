// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Classifies how a function uses a simple rest parameter so the compiler can
//! keep its elements in registers when no eager array is needed.

use super::ast_scan::{AstScan, walk_class, walk_expr, walk_function, walk_stmt};
use crate::atom::Atom;
use crate::compiler::emit::Compiler;
use crate::nesting::NestingGuard;
use crate::parser::PError as JsError;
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
        let arena = self.arena;
        let _ = walk_function(&mut self, arena, func, ());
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

    fn scan_call_callee(&mut self, callee: ExprId) -> Result<(), JsError> {
        let arena = self.arena;
        let stripped = self.strip(callee);
        let ExprKind::Member {
            object, property, ..
        } = &arena.expr(stripped).kind
        else {
            return self.expr(callee, (), false);
        };
        let (object, property) = (*object, *property);
        if !self.is_rest(object) {
            return self.expr(callee, (), false);
        }
        if self.nested > 0 {
            self.disqualified = true;
        } else {
            self.note_plain_read();
        }
        if let MemberProp::Expr(key) = property {
            self.expr(key, (), false)?;
        }
        Ok(())
    }

    fn scan_call_args(
        &mut self,
        id: ExprId,
        callee: ExprId,
        args: Range,
        optional: bool,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        let arg_ids = arena.expr_items(args);
        let trailing = self.nested == 0
            && !optional
            && !matches!(arena.expr(self.strip(callee)).kind, ExprKind::Super)
            && !self.compiler.chain_needs_optional(id);
        if trailing && self.scan_trailing_rest(arg_ids)? {
            return Ok(());
        }
        for &arg in arg_ids {
            self.expr(arg, (), false)?;
        }
        Ok(())
    }

    fn scan_trailing_rest(&mut self, arg_ids: &[ExprId]) -> Result<bool, JsError> {
        let Some((&last, prefix)) = arg_ids.split_last() else {
            return Ok(false);
        };
        let ExprKind::Spread { arg } = self.arena.expr(last).kind else {
            return Ok(false);
        };
        if !self.is_rest(arg) {
            return Ok(false);
        }
        if prefix
            .iter()
            .any(|&id| matches!(self.arena.expr(id).kind, ExprKind::Spread { .. }))
        {
            return Ok(false);
        }
        self.fast_use = true;
        for &arg in prefix {
            self.expr(arg, (), false)?;
        }
        Ok(true)
    }
}

impl AstScan for RestScan<'_> {
    type Ctx = ();

    fn deeper(&mut self) -> Result<Option<NestingGuard>, JsError> {
        let guard = crate::nesting::guard().ok();
        self.disqualified |= guard.is_none();
        Ok(guard)
    }

    fn function_guard(&mut self) -> Result<Option<NestingGuard>, JsError> {
        Ok(None)
    }

    fn class_enter(&mut self) -> Result<Option<NestingGuard>, JsError> {
        Ok(None)
    }

    fn class_exit(&mut self) {}

    fn branch_depth_mut(&mut self) -> &mut u32 {
        &mut self.branch_depth
    }

    fn binary_write(&self, _write: bool) -> bool {
        false
    }

    fn expr(&mut self, id: ExprId, ctx: (), write: bool) -> Result<(), JsError> {
        let arena = self.arena;
        walk_expr(self, arena, id, ctx, write)
    }

    fn stmt(&mut self, id: StmtId, ctx: ()) -> Result<(), JsError> {
        let arena = self.arena;
        walk_stmt(self, arena, id, ctx)
    }

    fn nested_function(&mut self, id: FnId, ctx: ()) -> Result<(), JsError> {
        let arena = self.arena;
        let Some(func) = arena.functions.get(id.0 as usize) else {
            return Ok(());
        };
        self.nested += 1;
        walk_function(self, arena, func, ctx)?;
        self.nested -= 1;
        Ok(())
    }

    fn class(&mut self, id: ClassId, ctx: ()) -> Result<(), JsError> {
        let arena = self.arena;
        walk_class(self, arena, id, ctx)
    }

    fn declare_ident(&mut self, atom: Atom, _ctx: ()) {
        if atom == self.rest_atom {
            self.disqualified = true;
        }
    }

    fn write_ident(&mut self, atom: Atom, _ctx: ()) {
        if atom == self.rest_atom {
            self.disqualified = true;
        }
    }

    fn operand_ident(&mut self, atom: Atom, _ctx: (), write: bool) {
        if atom != self.rest_atom {
            return;
        }
        if write || self.nested > 0 {
            self.disqualified = true;
        } else {
            self.note_plain_read();
        }
    }

    fn cover_initialized(
        &mut self,
        name: Atom,
        init: ExprId,
        _ctx: (),
        write: bool,
    ) -> Result<(), JsError> {
        if write && name == self.rest_atom {
            self.disqualified = true;
        }
        self.expr(init, (), false)
    }

    fn member(
        &mut self,
        object: ExprId,
        property: MemberProp,
        optional: bool,
        write: bool,
        _ctx: (),
    ) -> Result<(), JsError> {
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
                self.expr(key, (), false)?;
            }
            return Ok(());
        }
        self.expr(object, (), false)?;
        if let MemberProp::Expr(key) = property {
            self.expr(key, (), false)?;
        }
        Ok(())
    }

    fn call(
        &mut self,
        id: ExprId,
        callee: ExprId,
        args: Range,
        optional: bool,
        _ctx: (),
    ) -> Result<(), JsError> {
        if self.compiler.is_direct_eval_callee(callee) {
            self.disqualified = true;
        }
        self.scan_call_callee(callee)?;
        self.scan_call_args(id, callee, args, optional)?;
        Ok(())
    }

    fn new_expr(&mut self, callee: ExprId, args: Range, _ctx: ()) -> Result<(), JsError> {
        self.expr(callee, (), false)?;
        let arena = self.arena;
        let arg_ids = arena.expr_items(args);
        if self.nested == 0 && self.scan_trailing_rest(arg_ids)? {
            return Ok(());
        }
        for &arg in arg_ids {
            self.expr(arg, (), false)?;
        }
        Ok(())
    }

    fn delete_target(&mut self, arg: ExprId, _ctx: ()) -> Result<(), JsError> {
        let arena = self.arena;
        let id = self.strip(arg);
        match &arena.expr(id).kind {
            ExprKind::Identifier(atom) => {
                if *atom == self.rest_atom {
                    self.disqualified = true;
                }
                Ok(())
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
                    self.expr(key, (), false)?;
                }
                Ok(())
            }
            _ => self.expr(arg, (), false),
        }
    }

    fn function_prologue(&mut self, func: &FunctionAst, _ctx: ()) {
        if func.has_direct_eval {
            self.disqualified = true;
        }
    }

    fn preparsed_body(&mut self, _func: &FunctionAst, free_refs: &[Atom], no_refs: bool, _ctx: ()) {
        if no_refs || free_refs.contains(&self.rest_atom) {
            self.disqualified = true;
        }
    }

    fn class_field(&mut self, value: ExprId, ctx: ()) -> Result<(), JsError> {
        self.nested += 1;
        self.expr(value, ctx, false)?;
        self.nested -= 1;
        Ok(())
    }

    fn class_static_block(&mut self, body: Range, ctx: ()) -> Result<(), JsError> {
        let arena = self.arena;
        self.nested += 1;
        for &stmt in arena.stmt_items(body) {
            self.stmt(stmt, ctx)?;
        }
        self.nested -= 1;
        Ok(())
    }

    fn if_stmt(&mut self, mut id: StmtId, ctx: ()) -> Result<(), JsError> {
        let arena = self.arena;
        let depth = self.branch_depth;
        while let StmtKind::If {
            test,
            consequent,
            alternate,
        } = arena.stmt(id).kind
        {
            self.expr(test, ctx, false)?;
            self.branch_depth = depth + 1;
            self.stmt(consequent, ctx)?;
            id = alternate;
            if id.is_none() {
                break;
            }
        }
        self.stmt(id, ctx)?;
        self.branch_depth = depth;
        Ok(())
    }

    fn for_of_right(&mut self, _is_await: bool, right: ExprId, ctx: ()) -> Result<(), JsError> {
        self.expr(right, ctx, false)
    }

    fn with_enter(&mut self, ctx: ()) -> Self::Ctx {
        self.disqualified = true;
        ctx
    }

    fn function_decl(&mut self, func: FnId, ctx: ()) -> Result<(), JsError> {
        let arena = self.arena;
        if arena.functions[func.0 as usize].name == Some(self.rest_atom) {
            self.disqualified = true;
        }
        self.nested_function(func, ctx)
    }

    fn class_decl(&mut self, class: ClassId, ctx: ()) -> Result<(), JsError> {
        let arena = self.arena;
        if arena.classes.get(class.0 as usize).and_then(|c| c.name) == Some(self.rest_atom) {
            self.disqualified = true;
        }
        self.class(class, ctx)
    }
}
