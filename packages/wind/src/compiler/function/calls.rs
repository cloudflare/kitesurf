// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Call and super-call lowering.

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::scope::Resolved;
use crate::error::{ErrorKind, Span};
use crate::parser::PError as JsError;
use crate::parser::ast::*;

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

    pub(super) fn prepare_window_base(
        &mut self,
        dst: u8,
        after: u16,
        span: Span,
    ) -> Result<u8, JsError> {
        let temp_start = self.ctx().locals_next + self.ctx().temp_live;
        if u16::from(dst) + 1 == temp_start {
            let base = u16::from(dst);
            if base + 1 + after > crate::compiler::emit::MAX_LOCAL_REG {
                return Err(JsError::new(
                    ErrorKind::SyntaxError,
                    crate::compiler::spill::OUT_OF_REGISTERS,
                ));
            }
            let f = self.ctx_mut();
            f.temp_live += 1 + after;
            f.max_regs = f.max_regs.max(base + 1 + after);
            let _ = span;
            return Ok(dst);
        }
        self.alloc_temps(1 + after, span)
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

    pub(crate) fn emit_call_into(
        &mut self,
        dst: u8,
        callee: ExprId,
        args: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let node = self.arena.expr(callee);
        if matches!(node.kind, ExprKind::Super) {
            return self.emit_super_call(dst, args, span);
        }
        let arena = self.arena;
        let arg_ids = arena.expr_items(args);
        let argc = arg_ids.len() as u16;
        if arg_ids
            .iter()
            .any(|id| matches!(arena.expr(*id).kind, ExprKind::Spread { .. }))
        {
            if !self.is_direct_eval_callee(callee) && !self.window_fits(dst, 1 + argc) {
                if self.is_method_call(callee) {
                    let mark = self.temp_mark();
                    let _ = self.emit_large_method_call(dst, callee, arg_ids, true, span)?;
                    self.free_temps(mark);
                    return Ok(());
                }
                if !matches!(arena.expr(callee).kind, ExprKind::Member { .. }) {
                    return self.emit_large_plain_call(dst, callee, arg_ids, span);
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
            let mark = self.temp_mark();
            if !self.window_fits(dst, 1 + argc) {
                let _ = self.emit_large_method_call(dst, callee, arg_ids, true, span)?;
                self.free_temps(mark);
                return Ok(());
            }
            let base = self.prepare_call_base(dst, span)?;
            let result = self.fill_method_two_phase(base, callee, arg_ids, span);
            if result.is_ok() && base != dst {
                self.emit_mov(dst, base, span);
            }
            self.free_temps(mark);
            return result;
        }
        if let ExprKind::Member {
            object,
            property: MemberProp::Ident(atom),
            optional: false,
        } = node.kind
            && matches!(self.arena.expr(object).kind, ExprKind::Super)
        {
            let argc = self.arena.expr_items(args).len() as u16;
            if !self.temps_fit(argc.saturating_add(2)) {
                return self.emit_super_call_method(dst, MemberProp::Ident(atom), args, span);
            }
            return self.emit_super_method_call(dst, atom, args, span);
        }
        let inner = crate::compiler::expr::unwrap_paren(self.arena, callee);
        let dynamic_callee = self.is_dynamic_name(inner)?;
        let mark = self.temp_mark();
        if dynamic_callee {
            let base = self.prepare_window_base(dst, 1 + argc, span)?;
            let result = self.emit_plain_call_window(base, argc, callee, arg_ids, span);
            if result.is_ok() && base != dst {
                self.emit_mov(dst, base, span);
            }
            self.free_temps(mark);
            return result;
        }
        if !self.is_direct_eval_callee(callee) && !self.window_fits(dst, 1 + argc) {
            let result = self.emit_large_plain_call(dst, callee, arg_ids, span);
            self.free_temps(mark);
            return result;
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
                debug_assert_eq!(u16::from(reg), u16::from(base) + 2 + offset as u16);
                self.compile_expr_to(arg, reg)?;
            }
            if direct_eval {
                self.emit_direct_eval(base, argc as u8, false, span)?;
            } else {
                self.emit_abc(Opcode::Call, base, argc as u8, NO_RECEIVER, span);
            }
            Ok(())
        })();
        if result.is_ok() && base != dst {
            self.emit_mov(dst, base, span);
        }
        self.free_temps(mark);
        result
    }

    fn emit_spread_call_into(
        &mut self,
        dst: u8,
        callee: ExprId,
        arg_ids: &[ExprId],
        span: Span,
    ) -> Result<(), JsError> {
        let argc = arg_ids.len() as u16;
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
                    if let Some(slot) = self.reusable_ic_slot(atom) {
                        self.emit_abc(Opcode::GetPropIc, base, base + 1, slot, cspan);
                    } else {
                        let inner = self.temp_mark();
                        let key = self.alloc_temp(cspan)?;
                        self.emit_atom_key_const(atom, key, cspan)?;
                        self.emit_abc(Opcode::GetElem, base, base + 1, key, cspan);
                        self.free_temps(inner);
                    }
                }
                MemberProp::Expr(key_expr) => {
                    let inner = self.temp_mark();
                    let key = self.alloc_temp(cspan)?;
                    self.compile_expr_to(key_expr, key)?;
                    self.emit_abc(Opcode::GetElem, base, base + 1, key, cspan);
                    self.free_temps(inner);
                }
                MemberProp::Private(atom) => {
                    self.emit_private_get(base, base + 1, atom, cspan)?;
                }
            }
        } else {
            self.emit_callee(callee, base, span)?;
        }
        for (index, &arg) in arg_ids.iter().enumerate() {
            let reg = base + 2 + index as u8;
            if let ExprKind::Spread { arg: inner } = self.arena.expr(arg).kind {
                self.compile_expr_to(inner, reg)?;
            } else {
                self.compile_expr_to(arg, reg)?;
                self.wrap_spread_argument(reg, span);
            }
        }
        if self.is_direct_eval_callee(callee) {
            self.emit_direct_eval(base, argc as u8, true, span)?;
        } else {
            let payload = (base + 2) as u32 | ((argc as u32) << 8);
            self.emit_ext(ExtOp::CallSpread, base as u16, payload, span);
        }
        if base != dst {
            self.emit_mov(dst, base, span);
        }
        self.free_temps(mark);
        Ok(())
    }

    fn emit_plain_call_window(
        &mut self,
        base: u8,
        argc: u16,
        callee: ExprId,
        arg_ids: &[ExprId],
        span: Span,
    ) -> Result<(), JsError> {
        let is_direct_eval = self.is_direct_eval_callee(callee);
        self.emit_callee(callee, base, span)?;
        for (index, &arg) in arg_ids.iter().enumerate() {
            self.compile_expr_to(arg, base + 2 + index as u8)?;
        }
        if is_direct_eval {
            self.emit_direct_eval(base, argc as u8, false, span)?;
        } else {
            self.emit_abc(Opcode::Call, base, argc as u8, 0, span);
        }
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

    pub(super) fn is_direct_eval_callee(&self, mut callee: ExprId) -> bool {
        while let ExprKind::Paren { inner } = self.arena.expr(callee).kind {
            callee = inner;
        }
        matches!(
            self.arena.expr(callee).kind,
            ExprKind::Identifier(atom) if atom == self.atom_eval
        )
    }

    fn emit_super_call(&mut self, dst: u8, args: Range, span: Span) -> Result<(), JsError> {
        let arena = self.arena;
        let arg_ids = arena.expr_items(args);
        let argc = arg_ids.len() as u16;
        let mark = self.temp_mark();
        let (this, new_target) = self.emit_captured_constructor(span)?;
        let payload = if self.args_have_spread(args) || !self.temps_fit(argc.max(1)) {
            let flat = self.alloc_temp(span)?;
            self.emit_argument_array(flat, arg_ids, span)?;
            u32::from(flat) | (1u32 << 16)
        } else {
            let base = self.alloc_temps(argc.max(1), span)?;
            for (index, &arg) in arg_ids.iter().enumerate() {
                self.compile_expr_to(arg, base + index as u8)?;
            }
            base as u32 | ((argc as u32) << 8)
        };
        let dest = u16::from(dst) | (u16::from(this) << 8);
        let payload = payload | (u32::from(new_target) << 24);
        self.emit_ext(ExtOp::SuperConstruct, dest, payload, span);
        if self.ctx().prove_this_initialized {
            let ctx = self.ctx_mut();
            ctx.this_initialized = true;
            ctx.prove_this_initialized = false;
        }
        if self.ctx().flags & ChunkFlags::DERIVED_CTOR != 0
            && !self.pending_instance_fields.is_empty()
        {
            let fields = std::mem::take(&mut self.pending_instance_fields);
            self.emit_instance_fields(&fields, span)?;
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

    fn emit_super_method_call(
        &mut self,
        dst: u8,
        atom: Atom,
        args: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        let arg_ids = arena.expr_items(args);
        let argc = arg_ids.len() as u16;
        let mark = self.temp_mark();
        let base = self.alloc_temps(2 + argc, span)?;
        self.emit_this(base + 1, span)?;
        let atom_idx = self.chunk_atom_idx(atom)?;
        let payload = (base + 1) as u32 | ((atom_idx as u32) << 8);
        self.emit_ext(ExtOp::GetSuperProp, base as u16, payload, span);
        for (index, &arg) in arg_ids.iter().enumerate() {
            self.compile_expr_to(arg, base + 2 + index as u8)?;
        }
        self.emit_abc(Opcode::Call, base, argc as u8, 0, span);
        self.emit_mov(dst, base, span);
        self.free_temps(mark);
        Ok(())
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

    pub(crate) fn emit_method_window(
        &mut self,
        callee: ExprId,
        args: Range,
        span: Span,
    ) -> Result<u8, JsError> {
        let arg_ids = self.arena.expr_items(args);
        if let Some(list) = self.applied_arguments(callee, arg_ids) {
            let base = self.alloc_temp(span)?;
            self.emit_apply_arguments(base, list, callee, arg_ids[0], span)?;
            return Ok(base);
        }
        let argc = arg_ids.len() as u16;
        let has_spread = arg_ids
            .iter()
            .any(|id| matches!(self.arena.expr(*id).kind, ExprKind::Spread { .. }));
        if !self.temps_fit(2 + argc) {
            return self.emit_large_method_call(0, callee, arg_ids, false, span);
        }
        if has_spread {
            let base = self.alloc_temps(2 + argc, span)?;
            self.fill_method_window(base, callee, args, span)?;
            return Ok(base);
        }
        let base = self.alloc_temp(span)?;
        self.fill_method_two_phase(base, callee, arg_ids, span)?;
        Ok(base)
    }

    fn prepare_call_base(&mut self, dst: u8, span: Span) -> Result<u8, JsError> {
        let temp_start = self.ctx().locals_next + self.ctx().temp_live;
        if u16::from(dst) + 1 == temp_start {
            return Ok(dst);
        }
        self.alloc_temp(span)
    }

    fn fill_method_two_phase(
        &mut self,
        base: u8,
        callee: ExprId,
        arg_ids: &[ExprId],
        span: Span,
    ) -> Result<(), JsError> {
        let ExprKind::Member {
            object, property, ..
        } = self.arena.expr(callee).kind
        else {
            return Err(JsError::new(ErrorKind::InternalError, "not a method call"));
        };
        let MemberProp::Ident(atom) = property else {
            return Err(JsError::new(ErrorKind::InternalError, "not a method call"));
        };
        let receiver = self.alloc_temps(1, span)?;
        debug_assert_eq!(receiver, base + 1);
        self.compile_expr_to(object, base + 1)?;
        let slot = self.reusable_ic_slot(atom);
        if slot.is_none() {
            let mark = self.temp_mark();
            let key = self.alloc_temp(span)?;
            self.emit_atom_key_const(atom, key, span)?;
            self.emit_abc(Opcode::GetElem, base, base + 1, key, span);
            self.free_temps(mark);
        }
        let slot = self.load_method_before(base, slot, arg_ids, span)?;
        let argc = arg_ids.len() as u16;
        for (offset, &arg) in arg_ids.iter().enumerate() {
            let reg = self.alloc_temp(span)?;
            debug_assert_eq!(u16::from(reg), u16::from(base) + 2 + offset as u16);
            self.compile_expr_to(arg, reg)?;
        }
        match slot {
            Some(slot) => self.emit_abc(Opcode::CallMethodIc, base, argc as u8, slot, span),
            None => self.emit_abc(Opcode::Call, base, argc as u8, 0, span),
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
            if !self.is_inert(arg)? {
                self.emit_abc(Opcode::GetPropIc, base, base + 1, slot, span);
                return Ok(None);
            }
        }
        Ok(Some(slot))
    }

    fn fill_method_window(
        &mut self,
        base: u8,
        callee: ExprId,
        args: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        let arg_ids = arena.expr_items(args);
        let argc = arg_ids.len() as u16;
        let ExprKind::Member {
            object, property, ..
        } = self.arena.expr(callee).kind
        else {
            return Err(JsError::new(ErrorKind::InternalError, "not a method call"));
        };
        let MemberProp::Ident(atom) = property else {
            return Err(JsError::new(ErrorKind::InternalError, "not a method call"));
        };
        self.compile_expr_to(object, base + 1)?;
        let slot = self.reusable_ic_slot(atom);
        let has_spread = arg_ids
            .iter()
            .any(|id| matches!(self.arena.expr(*id).kind, ExprKind::Spread { .. }));
        if has_spread {
            if let Some(slot) = slot {
                self.emit_abc(Opcode::GetPropIc, base, base + 1, slot, span);
            } else {
                let mark = self.temp_mark();
                let key = self.alloc_temp(span)?;
                self.emit_atom_key_const(atom, key, span)?;
                self.emit_abc(Opcode::GetElem, base, base + 1, key, span);
                self.free_temps(mark);
            }
        } else if slot.is_none() {
            let mark = self.temp_mark();
            let key = self.alloc_temp(span)?;
            self.emit_atom_key_const(atom, key, span)?;
            self.emit_abc(Opcode::GetElem, base, base + 1, key, span);
            self.free_temps(mark);
        }
        let slot = match has_spread {
            true => None,
            false => self.load_method_before(base, slot, arg_ids, span)?,
        };
        for (index, &arg) in arg_ids.iter().enumerate() {
            let reg = base + 2 + index as u8;
            if let ExprKind::Spread { arg: inner } = self.arena.expr(arg).kind {
                self.compile_expr_to(inner, reg)?;
            } else {
                self.compile_expr_to(arg, reg)?;
                if has_spread {
                    self.wrap_spread_argument(reg, span);
                }
            }
        }
        if has_spread {
            let payload = (base + 2) as u32 | ((argc as u32) << 8);
            self.emit_ext(ExtOp::CallSpread, base as u16, payload, span);
            return Ok(());
        }
        match slot {
            Some(slot) => self.emit_abc(Opcode::CallMethodIc, base, argc as u8, slot, span),
            None => self.emit_abc(Opcode::Call, base, argc as u8, 0, span),
        }
        Ok(())
    }

    fn is_plain_method_member(&self, callee: ExprId) -> bool {
        if !self.is_method_call(callee) {
            return false;
        }
        matches!(
            self.arena.expr(callee).kind,
            ExprKind::Member {
                property: MemberProp::Ident(_),
                ..
            }
        )
    }

    /// Evaluates a chain of `a.m(...).n(...)` calls iteratively in a fixed window.
    fn try_emit_method_chain(
        &mut self,
        dst: u8,
        callee: ExprId,
        args: Range,
        span: Span,
    ) -> Result<bool, JsError> {
        let mut steps: SmallVec<[(ExprId, Range); 4]> = SmallVec::new();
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
                || !self.is_plain_method_member(inner_callee)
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
                let slot = self.reusable_ic_slot(atom);
                if slot.is_none() {
                    let key_mark = self.temp_mark();
                    let key = self.alloc_temp(span)?;
                    self.emit_atom_key_const(atom, key, span)?;
                    self.emit_abc(Opcode::GetElem, base_reg, base_reg + 1, key, span);
                    self.free_temps(key_mark);
                }
                let arg_ids = self.arena.expr_items(step_args);
                let slot = self.load_method_before(base_reg, slot, arg_ids, span)?;
                let argc = arg_ids.len() as u16;
                for (offset, &arg) in arg_ids.iter().enumerate() {
                    let reg = self.alloc_temp(span)?;
                    debug_assert_eq!(u16::from(reg), u16::from(base_reg) + 2 + offset as u16);
                    self.compile_expr_to(arg, reg)?;
                }
                match slot {
                    Some(slot) => {
                        self.emit_abc(Opcode::CallMethodIc, base_reg, argc as u8, slot, span)
                    }
                    None => self.emit_abc(Opcode::Call, base_reg, argc as u8, 0, span),
                }
                self.free_temps(window_mark);
                if index + 1 == count {
                    if base_reg != dst {
                        self.emit_mov(dst, base_reg, span);
                    }
                } else {
                    self.emit_mov(base_reg + 1, base_reg, span);
                }
            }
            Ok(())
        })();
        self.free_temps(mark);
        result.map(|_| true)
    }

    pub(crate) fn emit_new(
        &mut self,
        dst: u8,
        callee: ExprId,
        args: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        let arg_ids = arena.expr_items(args);
        let argc = arg_ids.len() as u16;
        let has_spread = arg_ids
            .iter()
            .any(|id| matches!(arena.expr(*id).kind, ExprKind::Spread { .. }));
        let mark = self.temp_mark();
        if !self.window_fits(dst, argc) {
            let base = self.prepare_window_base(dst, 1, span)?;
            self.compile_expr_to(callee, base)?;
            self.emit_argument_array(base + 1, arg_ids, span)?;
            let payload = u32::from(base + 1) | (1u32 << 8) | (1u32 << 16);
            self.emit_ext(ExtOp::ConstructSpread, base as u16, payload, span);
            if base != dst {
                self.emit_mov(dst, base, span);
            }
            self.free_temps(mark);
            return Ok(());
        }
        let base = self.prepare_window_base(dst, argc, span)?;
        let result = self.emit_new_window(base, argc, callee, arg_ids, has_spread, span);
        if result.is_ok() && base != dst {
            self.emit_mov(dst, base, span);
        }
        self.free_temps(mark);
        result
    }

    fn emit_new_window(
        &mut self,
        base: u8,
        argc: u16,
        callee: ExprId,
        args: &[ExprId],
        has_spread: bool,
        span: Span,
    ) -> Result<(), JsError> {
        self.compile_expr_to(callee, base)?;
        for (index, &arg) in args.iter().enumerate() {
            let reg = base + 1 + index as u8;
            if let ExprKind::Spread { arg: inner } = self.arena.expr(arg).kind {
                self.compile_expr_to(inner, reg)?;
            } else {
                self.compile_expr_to(arg, reg)?;
                if has_spread {
                    self.wrap_spread_argument(reg, span);
                }
            }
        }
        if has_spread {
            let payload = (base + 1) as u32 | ((argc as u32) << 8);
            self.emit_ext(ExtOp::ConstructSpread, base as u16, payload, span);
        } else {
            self.emit_abc(Opcode::Construct, base, argc as u8, 0, span);
        }
        Ok(())
    }
}
