// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Call and super-call lowering.

use alloc::vec::Vec;

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::expr::LargeCall;
use crate::compiler::scope::Resolved;
use crate::compiler::spill::{out_of_registers, reg_count, reg_index};
use crate::error::{ErrorKind, Span};
use crate::parser::PError as JsError;
use crate::parser::ast::*;
use crate::value::Value;

impl<'a> Compiler<'a> {
    /// Ends a function whose last statement does not. `prologue_end_pc` tells the end of a
    /// generator from its parameters by the instruction before the return, so that one stays.
    pub(super) fn emit_implicit_return(
        &mut self,
        is_generator: bool,
        span: Span,
    ) -> Result<(), JsError> {
        if !is_generator {
            self.emit_abx(Opcode::Return, 0, RETURN_UNDEFINED, span);
            return Ok(());
        }
        let mark = self.temp_mark();
        let dst = self.alloc_temp(span)?;
        self.emit_undefined(dst, span);
        self.emit_abx(Opcode::Return, dst, 0, span);
        self.free_temps(mark);
        Ok(())
    }

    #[optimize(size)]
    pub(super) fn prepare_window_base(
        &mut self,
        dst: u8,
        after: usize,
        span: Span,
    ) -> Result<u8, JsError> {
        let ctx = self.ctx();
        let temp_start = usize::from(ctx.locals_next) + usize::from(ctx.temp_live);
        if usize::from(dst) + 1 == temp_start {
            let max = usize::from(crate::compiler::emit::MAX_LOCAL_REG);
            if temp_start > max || after > max - temp_start {
                return Err(out_of_registers());
            }
            let needed = (temp_start + after) as u16;
            let f = self.ctx_mut();
            f.temp_live += (1 + after) as u16;
            f.max_regs = f.max_regs.max(needed);
            let _ = span;
            return Ok(dst);
        }
        self.alloc_temps(reg_count(after.saturating_add(1))?, span)
    }

    pub(super) fn stmt_is_direct_super_call(arena: &AstArena, stmt: StmtId) -> bool {
        let StmtKind::Expr { expr } = arena.stmt(stmt).kind else {
            return false;
        };
        let expr = crate::compiler::expr::unwrap_paren(arena, expr);
        let ExprKind::Call {
            callee,
            optional: false,
            ..
        } = arena.expr(expr).kind
        else {
            return false;
        };
        let callee = crate::compiler::expr::unwrap_paren(arena, callee);
        matches!(arena.expr(callee).kind, ExprKind::Super)
    }

    /// Compiles a returned expression, pushing `Return` into conditional arms so short branches
    /// avoid a move and jump. Caps nested consequent recursion so Wasm stack depth stays bounded.
    #[optimize(size)]
    pub(crate) fn compile_return_expr(&mut self, expr: ExprId, span: Span) -> Result<(), JsError> {
        self.compile_return_conditional(expr, span, 0)
    }

    #[optimize(size)]
    fn compile_return_conditional(
        &mut self,
        mut expr: ExprId,
        span: Span,
        depth: u8,
    ) -> Result<(), JsError> {
        loop {
            let id = crate::compiler::expr::unwrap_paren(self.arena, expr);
            match self.arena.expr(id).kind {
                ExprKind::Conditional {
                    test,
                    consequent,
                    alternate,
                } if depth < 8 => {
                    let else_label = self.new_label();
                    self.emit_branch_false(test, else_label, span)?;
                    self.compile_return_conditional(consequent, span, depth + 1)?;
                    self.bind_label(else_label);
                    expr = alternate;
                }
                ExprKind::Logical {
                    op: op @ (LogicalOp::And | LogicalOp::Or),
                    left,
                    right,
                } if depth < 8 && crate::compiler::expr::is_boolean_expr(self.arena, left) => {
                    let decided = op == LogicalOp::Or;
                    let decided_label = self.new_label();
                    self.emit_branch(left, decided_label, decided, span)?;
                    if crate::compiler::expr::is_boolean_expr(self.arena, right) {
                        self.emit_branch(right, decided_label, decided, span)?;
                        let mark = self.temp_mark();
                        let tmp = self.alloc_temp(span)?;
                        self.emit_bool(!decided, tmp, span);
                        self.emit_abx(Opcode::Return, tmp, 0, span);
                        self.bind_label(decided_label);
                        self.emit_bool(decided, tmp, span);
                        self.emit_abx(Opcode::Return, tmp, 0, span);
                        self.free_temps(mark);
                        return Ok(());
                    }
                    self.compile_return_conditional(right, span, depth + 1)?;
                    self.bind_label(decided_label);
                    let mark = self.temp_mark();
                    let tmp = self.alloc_temp(span)?;
                    self.emit_bool(decided, tmp, span);
                    self.emit_abx(Opcode::Return, tmp, 0, span);
                    self.free_temps(mark);
                    return Ok(());
                }
                ExprKind::Logical { op, left, right } if depth < 8 => {
                    let rhs_label = self.new_label();
                    if let Some(lreg) = self.try_direct_local(left)? {
                        self.emit_logical_continue_jump(op, lreg, rhs_label, span);
                        self.emit_abx(Opcode::Return, lreg, 0, span);
                    } else {
                        let mark = self.temp_mark();
                        let tmp = self.alloc_temp(span)?;
                        self.compile_expr_to(left, tmp)?;
                        self.emit_logical_continue_jump(op, tmp, rhs_label, span);
                        self.emit_abx(Opcode::Return, tmp, 0, span);
                        self.free_temps(mark);
                    }
                    self.bind_label(rhs_label);
                    expr = right;
                }
                _ => return self.compile_return_leaf(expr, span),
            }
        }
    }

    // Jump to the right-hand return arm when the left operand does not short-circuit,
    // letting the deciding operand fall straight through to `Return` with no join `Mov`.
    fn emit_logical_continue_jump(&mut self, op: LogicalOp, reg: u8, rhs_label: usize, span: Span) {
        match op {
            LogicalOp::Or => self.emit_jmp_if_false_label(reg, rhs_label, span),
            LogicalOp::And => self.emit_jmp_if_true_label(reg, rhs_label, span),
            LogicalOp::Nullish => {
                self.emit_ext_nullish_jump(ExtOp::JmpIfNullish, reg, rhs_label, span);
            }
        }
    }

    fn peephole_mov_to_return(&mut self, dst: u8) -> bool {
        let f = self.ctx_mut();
        let end = f.code.len();
        if f.last_label == Some(end) {
            return false;
        }
        let Some(pc) = f.last_op else {
            return false;
        };
        if pc + 1 != end {
            return false;
        }
        let word = f.code[pc];
        if decode_op(word) != Opcode::Mov || decode_a(word) != dst {
            return false;
        }
        let src = decode_bx(word);
        if src > u16::from(u8::MAX) {
            return false;
        }
        f.code[pc] = encode_abx(Opcode::Return, src as u8, 0);
        true
    }

    fn compile_return_leaf(&mut self, expr: ExprId, span: Span) -> Result<(), JsError> {
        if self.try_compile_return_iter_result(expr, span)? {
            return Ok(());
        }
        if let Some(local) = self.try_direct_local(expr)? {
            self.emit_abx(Opcode::Return, local, 0, span);
            return Ok(());
        }
        let mark = self.temp_mark();
        let dst = self.alloc_temp(span)?;
        let result = self.compile_expr_to(expr, dst);
        if result.is_ok() && !self.peephole_mov_to_return(dst) {
            self.emit_abx(Opcode::Return, dst, 0, span);
        }
        self.free_temps(mark);
        result
    }

    #[optimize(size)]
    pub(crate) fn emit_call_into(
        &mut self,
        dst: u8,
        callee: ExprId,
        args: Range,
        span: Span,
    ) -> Result<(), JsError> {
        if matches!(self.arena.expr(callee).kind, ExprKind::Super) {
            return self.emit_super_call(dst, args, span);
        }
        let arena = self.arena;
        let arg_ids = arena.expr_items(args);
        let argc = arg_ids.len();
        if self.args_have_spread(args) {
            if !self.is_direct_eval_callee(callee) && !self.window_fits(dst, 1 + argc) {
                if let ExprKind::Member {
                    object,
                    property,
                    optional: false,
                } = arena.expr(callee).kind
                {
                    if matches!(arena.expr(object).kind, ExprKind::Super) {
                        return self.emit_super_call_method(dst, property, args, span);
                    }
                    let call = match property {
                        MemberProp::Ident(atom) => LargeCall::Method { object, atom },
                        MemberProp::Expr(key) => LargeCall::Computed { object, key },
                        MemberProp::Private(raw) => LargeCall::Private { object, raw },
                    };
                    return self.emit_large_call(dst, call, arg_ids, true, span);
                }
                if !matches!(arena.expr(callee).kind, ExprKind::Member { .. }) {
                    let call = LargeCall::Plain(callee);
                    return self.emit_large_call(dst, call, arg_ids, true, span);
                }
            }
            return self.emit_spread_call_into(dst, callee, arg_ids, span);
        }
        if self.is_method_call(callee) {
            if let Some(list) = self.applied_arguments(callee, arg_ids) {
                let mark = self.temp_mark();
                let base = self.prepare_call_base(dst, span)?;
                self.emit_apply_arguments(base, list, callee, arg_ids[0], span)?;
                self.emit_mov(dst, base, span);
                self.free_temps(mark);
                return Ok(());
            }
            if self.window_fits(dst, 1 + argc)
                && self.try_emit_method_chain(dst, callee, args, span)?
            {
                return Ok(());
            }
            if !self.window_fits(dst, 1 + argc) {
                return self.emit_large_method_call(dst, callee, arg_ids, true, span);
            }
            let mark = self.temp_mark();
            let base = self.prepare_call_base(dst, span)?;
            let result = self.fill_method_two_phase(base, callee, arg_ids, span);
            return self.finish_window(dst, base, mark, result, span);
        }
        let inner = crate::compiler::expr::unwrap_paren(self.arena, callee);
        let dynamic_callee = self.is_dynamic_name(inner)?;
        if self.is_direct_eval_callee(callee) && !self.window_fits(dst, 1 + argc) {
            return self.emit_large_direct_eval(dst, callee, arg_ids, span);
        }
        if !dynamic_callee
            && !self.is_direct_eval_callee(callee)
            && !self.window_fits(dst, 1 + argc)
        {
            let call = LargeCall::Plain(callee);
            return self.emit_large_call(dst, call, arg_ids, true, span);
        }
        let mark = self.temp_mark();
        if dynamic_callee {
            if !self.is_direct_eval_callee(callee) && !self.window_fits(dst, 1 + argc) {
                let call = LargeCall::Plain(callee);
                let result = self.emit_large_call(dst, call, arg_ids, true, span);
                self.free_temps(mark);
                return result;
            }
            let base = self.prepare_window_base(dst, 1 + argc, span)?;
            let count = reg_index(argc)?;
            let result = self.emit_plain_call_window(base, count, callee, arg_ids, span);
            return self.finish_window(dst, base, mark, result, span);
        }
        let base = self.prepare_call_base(dst, span)?;
        let result = (|| {
            self.compile_expr_to(callee, base)?;
            let window = self.alloc_temps(1, span)?;
            debug_assert_eq!(window, base + 1);
            let direct_eval = self.is_direct_eval_callee(callee);
            if direct_eval {
                self.emit_undefined(base + 1, span);
            }
            for (offset, &arg) in arg_ids.iter().enumerate() {
                let reg = self.alloc_temp(span)?;
                debug_assert_eq!(usize::from(reg), usize::from(base) + 2 + offset);
                self.compile_expr_to(arg, reg)?;
            }
            let count = reg_index(argc)?;
            if direct_eval {
                self.emit_direct_eval(base, count, false, span)?;
            } else {
                self.emit_abc(Opcode::Call, base, count, NO_RECEIVER, span);
            }
            Ok(())
        })();
        self.finish_window(dst, base, mark, result, span)
    }

    #[optimize(size)]
    fn emit_spread_call_into(
        &mut self,
        dst: u8,
        callee: ExprId,
        arg_ids: &[ExprId],
        span: Span,
    ) -> Result<(), JsError> {
        let argc = arg_ids.len();
        if self.is_direct_eval_callee(callee) && !self.window_fits(dst, 1 + argc) {
            return self.emit_large_direct_eval(dst, callee, arg_ids, span);
        }
        let mark = self.temp_mark();
        let base = self.prepare_window_base(dst, 1 + argc, span)?;
        let node = self.arena.expr(callee);
        let cspan = node.span;
        if let ExprKind::Member {
            object,
            property,
            optional: false,
        } = node.kind
            && !matches!(self.arena.expr(object).kind, ExprKind::Super)
        {
            self.compile_expr_to(object, base + 1)?;
            match property {
                MemberProp::Ident(atom) => {
                    self.emit_atom_get(base, base + 1, atom, true, cspan)?;
                }
                MemberProp::Expr(key_expr) => {
                    self.emit_computed_get(base, base + 1, key_expr, cspan)?;
                }
                MemberProp::Private(atom) => {
                    self.emit_private_get(base, base + 1, atom, cspan)?;
                }
            }
        } else {
            self.emit_callee(callee, base, span)?;
        }
        if !self.is_direct_eval_callee(callee)
            && let Some((prefix, rest)) = self.trailing_virtual_rest(arg_ids)
        {
            self.emit_rest_spread_call(base, prefix, rest, false, span)?;
            self.emit_mov(dst, base, span);
            self.free_temps(mark);
            return Ok(());
        }
        if !self.is_direct_eval_callee(callee)
            && let Some((prefix, tail)) = self.trailing_spread(arg_ids)
        {
            self.emit_tail_spread_call(base, prefix, tail, false, span)?;
            self.emit_mov(dst, base, span);
            self.free_temps(mark);
            return Ok(());
        }
        self.emit_call_args(base + 2, arg_ids, true, span)?;
        if self.is_direct_eval_callee(callee) {
            self.emit_direct_eval(base, reg_index(argc)?, true, span)?;
        } else {
            let payload = u32::from(base + 2) | (u32::from(reg_count(argc)?) << 8);
            self.emit_ext(ExtOp::CallSpread, u16::from(base), payload, span);
        }
        self.emit_mov(dst, base, span);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_plain_call_window(
        &mut self,
        base: u8,
        argc: u8,
        callee: ExprId,
        arg_ids: &[ExprId],
        span: Span,
    ) -> Result<(), JsError> {
        let is_direct_eval = self.is_direct_eval_callee(callee);
        self.emit_callee(callee, base, span)?;
        self.emit_call_args(base + 2, arg_ids, false, span)?;
        if is_direct_eval {
            self.emit_direct_eval(base, argc, false, span)?;
        } else {
            self.emit_abc(Opcode::Call, base, argc, 0, span);
        }
        Ok(())
    }

    #[optimize(size)]
    fn emit_large_direct_eval(
        &mut self,
        dst: u8,
        callee: ExprId,
        arg_ids: &[ExprId],
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let base = self.prepare_window_base(dst, 2, span)?;
        self.emit_callee(callee, base, span)?;
        self.emit_argument_array(base + 2, arg_ids, span)?;
        self.emit_direct_eval(base, 1, true, span)?;
        self.emit_mov(dst, base, span);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_direct_eval(
        &mut self,
        base: u8,
        argc: u8,
        spread: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let in_params = self.ctx().eval.in_params;
        let scope_const = self.record_eval_scope(in_params)?;
        let source = self.scope_source().unwrap_or(SCOPE_FROM_CLOSURE);
        let arg0 = u16::from(base) | (u16::from(source) << 8);
        let flags = u8::from(self.ctx().class_init)
            | (u8::from(spread) << 1)
            | (u8::from(self.ctx().super_call) << 2);
        let payload = u32::from(argc) | (u32::from(flags) << 8) | (u32::from(scope_const) << 16);
        self.emit_ext(ExtOp::CallDirectEval, arg0, payload, span);
        Ok(())
    }

    pub(crate) fn is_direct_eval_callee(&self, mut callee: ExprId) -> bool {
        while let ExprKind::Paren { inner } = self.arena.expr(callee).kind {
            callee = inner;
        }
        matches!(
            self.arena.expr(callee).kind,
            ExprKind::Identifier(atom) if atom == self.atom_eval
        )
    }

    #[optimize(size)]
    fn emit_super_call(&mut self, dst: u8, args: Range, span: Span) -> Result<(), JsError> {
        let arena = self.arena;
        let arg_ids = arena.expr_items(args);
        let argc = arg_ids.len();
        let mark = self.temp_mark();
        let (this, new_target) = self.emit_captured_constructor(span)?;
        let payload = if self.args_have_spread(args) || !self.temps_fit(argc.max(1)) {
            let flat = self.alloc_temp(span)?;
            self.emit_argument_array(flat, arg_ids, span)?;
            u32::from(flat) | (1u32 << 16)
        } else {
            let base = self.alloc_temps(reg_count(argc.max(1))?, span)?;
            self.emit_call_args(base, arg_ids, false, span)?;
            u32::from(base) | (u32::from(reg_count(argc)?) << 8)
        };
        let dest = u16::from(dst) | (u16::from(this) << 8);
        let payload = payload | (u32::from(new_target) << 24);
        self.emit_ext(ExtOp::SuperConstruct, dest, payload, span);
        if self.ctx().prove_this_initialized {
            let cur = self.cur;
            let ctx = self.ctx_mut();
            ctx.this_initialized = true;
            ctx.prove_this_initialized = false;
            self.invalidate_snapshot(cur);
        }
        // Derived constructors run field init immediately after their own super() call.
        // Arrow and direct-eval frames keep init_fields false so super_construct runs it.
        if self.ctx().init_fields && self.ctx().flags & ChunkFlags::DERIVED_CTOR != 0 {
            self.emit_ext(ExtOp::InitFields, 0, 0, span);
        }
        self.free_temps(mark);
        Ok(())
    }

    /// An arrow can call `super()` after its constructor has returned. So it brings what it
    /// captured: the number of `this` plus one, and a register with `new.target`. Else zeros.
    fn emit_captured_constructor(&mut self, span: Span) -> Result<(u8, u8), JsError> {
        let Resolved::Upval { index: this, .. } = self.resolve_static(self.atom_this)? else {
            return Ok((0, 0));
        };
        let target = self.resolve_static(self.atom_new_target)?;
        let (Ok(this), Resolved::Upval { index: target, .. }) = (u8::try_from(this + 1), target)
        else {
            return Ok((0, 0));
        };
        let reg = self.alloc_temp(span)?;
        self.emit_abx(Opcode::GetUpval, reg, target, span);
        Ok((this, reg))
    }
}

impl<'a> Compiler<'a> {
    pub(crate) fn is_method_call(&self, callee: ExprId) -> bool {
        let ExprKind::Member {
            property: MemberProp::Ident(_),
            optional: false,
            object,
            ..
        } = self.arena.expr(callee).kind
        else {
            return false;
        };
        !matches!(self.arena.expr(object).kind, ExprKind::Super)
    }

    #[optimize(size)]
    pub(crate) fn emit_method_window(
        &mut self,
        callee: ExprId,
        args: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let arg_ids = self.arena.expr_items(args);
        if let Some(list) = self.applied_arguments(callee, arg_ids) {
            let base = self.alloc_temp(span)?;
            self.emit_apply_arguments(base, list, callee, arg_ids[0], span)?;
            return Ok(());
        }
        let argc = arg_ids.len();
        let has_spread = self.args_have_spread(args);
        if !self.temps_fit(2 + argc) {
            return self.emit_large_method_call(0, callee, arg_ids, false, span);
        }
        if has_spread {
            let base = self.alloc_temps(reg_count(2 + argc)?, span)?;
            self.fill_spread_method_window(base, callee, arg_ids, span)?;
            return Ok(());
        }
        let base = self.alloc_temp(span)?;
        self.fill_method_two_phase(base, callee, arg_ids, span)
    }

    fn finish_window(
        &mut self,
        dst: u8,
        base: u8,
        mark: u16,
        result: Result<(), JsError>,
        span: Span,
    ) -> Result<(), JsError> {
        if result.is_ok() {
            self.emit_mov(dst, base, span);
        }
        self.free_temps(mark);
        result
    }

    fn prepare_call_base(&mut self, dst: u8, span: Span) -> Result<u8, JsError> {
        let temp_start = self.ctx().locals_next + self.ctx().temp_live;
        if u16::from(dst) + 1 == temp_start {
            return Ok(dst);
        }
        self.alloc_temp(span)
    }

    fn method_target(&self, callee: ExprId) -> Result<(ExprId, Atom), JsError> {
        let ExprKind::Member {
            object, property, ..
        } = self.arena.expr(callee).kind
        else {
            return Err(JsError::new(ErrorKind::InternalError, "not a method call"));
        };
        let MemberProp::Ident(atom) = property else {
            return Err(JsError::new(ErrorKind::InternalError, "not a method call"));
        };
        Ok((object, atom))
    }

    #[optimize(size)]
    fn fill_method_two_phase(
        &mut self,
        base: u8,
        callee: ExprId,
        arg_ids: &[ExprId],
        span: Span,
    ) -> Result<(), JsError> {
        let (object, atom) = self.method_target(callee)?;
        if self.try_emit_regexp_test_lit(base, object, atom, arg_ids, span)? {
            return Ok(());
        }
        let receiver = self.alloc_temps(1, span)?;
        debug_assert_eq!(receiver, base + 1);
        self.compile_expr_to(object, base + 1)?;
        if self.try_emit_regexp_replace_lit(base, atom, arg_ids, span)? {
            return Ok(());
        }
        self.emit_method_call_from_receiver(base, atom, arg_ids, span)
    }

    fn regexp_literal_const(
        &mut self,
        object: ExprId,
    ) -> Result<Option<(u16, RegExpFlags)>, JsError> {
        let object = crate::compiler::expr::unwrap_paren(self.arena, object);
        let ExprKind::RegExp { pattern, flags } = self.arena.expr(object).kind else {
            return Ok(None);
        };
        let pattern_id = self.intern_pool_str(pattern);
        let pat_idx = self.intern_const(Value::from_string(pattern_id))?;
        Ok(u16::try_from(pat_idx).ok().map(|pat| (pat, flags)))
    }

    fn try_emit_regexp_test_lit(
        &mut self,
        base: u8,
        object: ExprId,
        atom: Atom,
        arg_ids: &[ExprId],
        span: Span,
    ) -> Result<bool, JsError> {
        if self.atoms.resolve(atom) != Some("test") || arg_ids.len() != 1 {
            return Ok(false);
        }
        let object = crate::compiler::expr::unwrap_paren(self.arena, object);
        if !matches!(self.arena.expr(object).kind, ExprKind::RegExp { .. }) {
            return Ok(false);
        }
        if !self.is_inert(arg_ids[0])? {
            return Ok(false);
        }
        let Some((pat, flags)) = self.regexp_literal_const(object)? else {
            return Ok(false);
        };
        let rx_reg = self.alloc_temp(span)?;
        debug_assert_eq!(rx_reg, base + 1);
        let arg_reg = self.alloc_temp(span)?;
        debug_assert_eq!(arg_reg, base + 2);
        self.compile_expr_to(arg_ids[0], arg_reg)?;
        let arg0 = u16::from(base) | (u16::from(REGEXP_TEST_LIT) << 8);
        let payload = u32::from(pat) | (u32::from(flags.0) << 16);
        self.emit_ext(ExtOp::NewRegExp, arg0, payload, span);
        Ok(true)
    }

    fn try_emit_regexp_replace_lit(
        &mut self,
        base: u8,
        atom: Atom,
        arg_ids: &[ExprId],
        span: Span,
    ) -> Result<bool, JsError> {
        if self.atoms.resolve(atom) != Some("replace") || arg_ids.len() != 2 {
            return Ok(false);
        }
        let object = crate::compiler::expr::unwrap_paren(self.arena, arg_ids[0]);
        if !matches!(self.arena.expr(object).kind, ExprKind::RegExp { .. }) {
            return Ok(false);
        }
        let Some((pat, flags)) = self.regexp_literal_const(object)? else {
            return Ok(false);
        };
        self.emit_atom_get(base, base + 1, atom, true, span)?;
        let rx_reg = self.alloc_temp(span)?;
        debug_assert_eq!(rx_reg, base + 2);
        let repl_reg = self.alloc_temp(span)?;
        debug_assert_eq!(repl_reg, base + 3);
        self.compile_expr_to(arg_ids[1], repl_reg)?;
        let arg0 = u16::from(base) | (u16::from(REGEXP_REPLACE_LIT) << 8);
        let payload = u32::from(pat) | (u32::from(flags.0) << 16);
        self.emit_ext(ExtOp::NewRegExp, arg0, payload, span);
        Ok(true)
    }

    /// Calls the method named `atom` whose receiver is already in `base + 1`.
    #[optimize(size)]
    fn emit_method_call_from_receiver(
        &mut self,
        base: u8,
        atom: Atom,
        arg_ids: &[ExprId],
        span: Span,
    ) -> Result<(), JsError> {
        let slot = self.reusable_ic_slot(atom);
        if slot.is_none() {
            self.emit_atom_get_fallback(base, base + 1, atom, span)?;
        }
        // Object.assign's shortcut only handles argc == 2; keep other arities on GetPropIc +
        // Call so CallMethodIc's fallback does not re-read the property on every iteration.
        let slot = if let Some(s) = slot
            && self.atoms.resolve(atom) == Some("assign")
            && arg_ids.len() != 2
        {
            self.emit_abc(Opcode::GetPropIc, base, base + 1, s, span);
            None
        } else {
            self.load_method_before(base, slot, arg_ids, span)?
        };
        let argc = reg_index(arg_ids.len())?;
        for (offset, &arg) in arg_ids.iter().enumerate() {
            let reg = self.alloc_temp(span)?;
            debug_assert_eq!(usize::from(reg), usize::from(base) + 2 + offset);
            self.compile_expr_to(arg, reg)?;
        }
        match slot {
            Some(slot) => self.emit_abc(Opcode::CallMethodIc, base, argc, slot, span),
            None => self.emit_abc(Opcode::Call, base, argc, 0, span),
        }
        Ok(())
    }

    /// Reads the method into `base` when evaluating `args` could run code that replaces it.
    /// Returns the slot only if the call itself can still read the method.
    pub(crate) fn load_method_before(
        &mut self,
        base: u8,
        slot: Option<u8>,
        args: &[ExprId],
        span: Span,
    ) -> Result<Option<u8>, JsError> {
        let Some(slot) = slot else {
            return Ok(None);
        };
        for &arg in args {
            if !self.is_pure(arg)? {
                self.emit_abc(Opcode::GetPropIc, base, base + 1, slot, span);
                return Ok(None);
            }
        }
        Ok(Some(slot))
    }

    #[optimize(size)]
    fn fill_spread_method_window(
        &mut self,
        base: u8,
        callee: ExprId,
        arg_ids: &[ExprId],
        span: Span,
    ) -> Result<(), JsError> {
        let (object, atom) = self.method_target(callee)?;
        self.compile_expr_to(object, base + 1)?;
        self.emit_atom_get(base, base + 1, atom, true, span)?;
        if let Some((prefix, rest)) = self.trailing_virtual_rest(arg_ids) {
            return self.emit_rest_spread_call(base, prefix, rest, false, span);
        }
        if let Some((prefix, tail)) = self.trailing_spread(arg_ids) {
            return self.emit_tail_spread_call(base, prefix, tail, false, span);
        }
        self.emit_call_args(base + 2, arg_ids, true, span)?;
        let argc = reg_count(arg_ids.len())?;
        let payload = u32::from(base + 2) | (u32::from(argc) << 8);
        self.emit_ext(ExtOp::CallSpread, u16::from(base), payload, span);
        Ok(())
    }

    /// Evaluates a chain of `a.m(...).n(...)` calls iteratively in a fixed window.
    #[optimize(size)]
    fn try_emit_method_chain(
        &mut self,
        dst: u8,
        callee: ExprId,
        args: Range,
        span: Span,
    ) -> Result<bool, JsError> {
        let mut steps: Vec<(ExprId, Range)> = Vec::new();
        let mut method_callee = callee;
        let mut method_args = args;
        let base_expr;
        loop {
            let ExprKind::Member { object, .. } = self.arena.expr(method_callee).kind else {
                return Ok(false);
            };
            let arg_ids = self.arena.expr_items(method_args);
            if arg_ids.len() > 200
                || arg_ids
                    .iter()
                    .any(|id| matches!(self.arena.expr(*id).kind, ExprKind::Spread { .. }))
            {
                return Ok(false);
            }
            steps.push((method_callee, method_args));
            let ExprKind::Call {
                callee: inner_callee,
                args: inner_args,
                optional: false,
            } = self.arena.expr(object).kind
            else {
                base_expr = object;
                break;
            };
            if self.chain_needs_optional(object)
                || self.args_have_spread(inner_args)
                || !self.is_method_call(inner_callee)
                || self
                    .applied_arguments(inner_callee, self.arena.expr_items(inner_args))
                    .is_some()
            {
                base_expr = object;
                break;
            }
            method_callee = inner_callee;
            method_args = inner_args;
        }
        if steps.len() < 2 {
            return Ok(false);
        }
        let mark = self.temp_mark();
        let base_reg = self.prepare_call_base(dst, span)?;
        let receiver = self.alloc_temps(1, span)?;
        debug_assert_eq!(receiver, base_reg + 1);
        let result = (|| {
            self.compile_expr_to(base_expr, base_reg + 1)?;
            let window_mark = self.temp_mark();
            let count = steps.len();
            for (index, &(step_callee, step_args)) in steps.iter().rev().enumerate() {
                let ExprKind::Member {
                    property: MemberProp::Ident(atom),
                    ..
                } = self.arena.expr(step_callee).kind
                else {
                    return Err(JsError::new(ErrorKind::InternalError, "not a method call"));
                };
                let span = self.arena.expr(step_callee).span;
                let arg_ids = self.arena.expr_items(step_args);
                if !self.try_emit_regexp_replace_lit(base_reg, atom, arg_ids, span)? {
                    self.emit_method_call_from_receiver(base_reg, atom, arg_ids, span)?;
                }
                self.free_temps(window_mark);
                if index + 1 == count {
                    self.emit_mov(dst, base_reg, span);
                } else {
                    self.emit_mov(base_reg + 1, base_reg, span);
                }
            }
            Ok(())
        })();
        self.free_temps(mark);
        result.map(|_| true)
    }

    #[optimize(size)]
    pub(crate) fn emit_new(
        &mut self,
        dst: u8,
        callee: ExprId,
        args: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        let arg_ids = arena.expr_items(args);
        let argc = arg_ids.len();
        let has_spread = self.args_have_spread(args);
        let mark = self.temp_mark();
        if !self.window_fits(dst, argc) {
            let base = self.prepare_window_base(dst, 1, span)?;
            self.compile_expr_to(callee, base)?;
            self.emit_argument_array(base + 1, arg_ids, span)?;
            let payload = u32::from(base + 1) | (1u32 << 8) | (1u32 << 16);
            self.emit_ext(ExtOp::ConstructSpread, u16::from(base), payload, span);
            self.emit_mov(dst, base, span);
            self.free_temps(mark);
            return Ok(());
        }
        let base = self.prepare_window_base(dst, argc, span)?;
        let count = reg_index(argc)?;
        let result = self.emit_new_window(base, count, callee, arg_ids, has_spread, span);
        self.finish_window(dst, base, mark, result, span)
    }

    fn emit_new_window(
        &mut self,
        base: u8,
        argc: u8,
        callee: ExprId,
        args: &[ExprId],
        has_spread: bool,
        span: Span,
    ) -> Result<(), JsError> {
        self.compile_expr_to(callee, base)?;
        if has_spread && let Some((prefix, rest)) = self.trailing_virtual_rest(args) {
            return self.emit_rest_spread_call(base, prefix, rest, true, span);
        }
        if has_spread && let Some((prefix, tail)) = self.trailing_spread(args) {
            return self.emit_tail_spread_call(base, prefix, tail, true, span);
        }
        self.emit_call_args(base + 1, args, has_spread, span)?;
        if has_spread {
            let payload = u32::from(base + 1) | (u32::from(argc) << 8);
            self.emit_ext(ExtOp::ConstructSpread, u16::from(base), payload, span);
        } else {
            self.emit_abc(Opcode::Construct, base, argc, 0, span);
        }
        Ok(())
    }
}
