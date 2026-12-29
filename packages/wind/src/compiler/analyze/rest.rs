use super::walk::{AstScan, scan_class, scan_expr, scan_function, scan_stmt};
use crate::parser::PError as JsError;
pub(crate) enum RestUse {
    pub(crate) fn rest_param_use(&self, fn_id: FnId, rest_atom: Atom) -> RestUse {
        let arena = self.arena;
        let _ = scan_function(&mut self, arena, func, ());
    fn scan_call_callee(&mut self, callee: ExprId) -> Result<(), JsError> {
            return self.expr(callee, (), false);
            return self.expr(callee, (), false);
            self.expr(key, (), false)?;
        Ok(())
    fn scan_call_args(
        &mut self,
        id: ExprId,
        callee: ExprId,
        args: Range,
        optional: bool,
    ) -> Result<(), JsError> {
        if trailing && self.scan_trailing_rest(arg_ids)? {
            return Ok(());
            self.expr(arg, (), false)?;
        Ok(())
    fn scan_trailing_rest(&mut self, arg_ids: &[ExprId]) -> Result<bool, JsError> {
            return Ok(false);
            return Ok(false);
            return Ok(false);
            return Ok(false);
            self.expr(arg, (), false)?;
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
        scan_expr(self, arena, id, ctx, write)
    }

    fn stmt(&mut self, id: StmtId, ctx: ()) -> Result<(), JsError> {
        let arena = self.arena;
        scan_stmt(self, arena, id, ctx)
    }

    fn nested_function(&mut self, id: FnId, ctx: ()) -> Result<(), JsError> {
        let arena = self.arena;
        let Some(func) = arena.functions.get(id.0 as usize) else {
            return Ok(());
        };
        self.nested += 1;
        scan_function(self, arena, func, ctx)?;
        self.nested -= 1;
        Ok(())
    }

    fn class(&mut self, id: ClassId, ctx: ()) -> Result<(), JsError> {
        let arena = self.arena;
        scan_class(self, arena, id, ctx)
    }

    fn declare_ident(&mut self, atom: Atom, _ctx: ()) {
        if atom == self.rest_atom {
            self.disqualified = true;
    fn write_ident(&mut self, atom: Atom, _ctx: ()) {
        if atom == self.rest_atom {
            self.disqualified = true;
    }

    fn operand_ident(&mut self, atom: Atom, _ctx: (), write: bool) {
        if atom != self.rest_atom {
        if write || self.nested > 0 {
            self.disqualified = true;
        } else {
            self.note_plain_read();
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
        self.expr(init, (), false)
    fn member(
        &mut self,
        object: ExprId,
        property: MemberProp,
        optional: bool,
        write: bool,
        _ctx: (),
    ) -> Result<(), JsError> {
                self.expr(key, (), false)?;
            return Ok(());
        self.expr(object, (), false)?;
            self.expr(key, (), false)?;
        Ok(())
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
        let arg_ids = arena.expr_items(args);
        if self.nested == 0 && self.scan_trailing_rest(arg_ids)? {
            return Ok(());
        }
        for &arg in arg_ids {
            self.expr(arg, (), false)?;
        Ok(())
    fn delete_target(&mut self, arg: ExprId, _ctx: ()) -> Result<(), JsError> {
        let id = self.strip(arg);
        match &arena.expr(id).kind {
            ExprKind::Identifier(atom) => {
                if *atom == self.rest_atom {
                    self.disqualified = true;
                }
                Ok(())
            ExprKind::Member {
                object, property, ..
            } if self.is_rest(*object) => {
                let property = *property;
                if self.nested > 0 {
                    self.disqualified = true;
                } else {
                    self.note_plain_read();
                if let MemberProp::Expr(key) = property {
                    self.expr(key, (), false)?;
                }
                Ok(())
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
        self.nested -= 1;
        Ok(())
    fn if_stmt(&mut self, mut id: StmtId, ctx: ()) -> Result<(), JsError> {
            self.expr(test, ctx, false)?;
            self.stmt(consequent, ctx)?;
        self.stmt(id, ctx)?;
        Ok(())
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
        self.nested_function(func, ctx)
    }

    fn class_decl(&mut self, class: ClassId, ctx: ()) -> Result<(), JsError> {
        if arena.classes.get(class.0 as usize).and_then(|c| c.name) == Some(self.rest_atom) {
            self.disqualified = true;
        self.class(class, ctx)
