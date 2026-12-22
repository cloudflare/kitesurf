// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Function, arrow, method, and root chunk compilation.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::dynamic_scope::DynamicScope;
use crate::compiler::emit::Compiler;
use crate::compiler::module::ModulePart;
use crate::compiler::scope::{
    analyze_lexicals, collect_block_lexicals, collect_function_vars, BindingKind,
};
use smallvec::SmallVec;
use crate::parser::PError as JsError;
use crate::error::{ErrorKind, Span};
use crate::parser::ast::*;
use crate::value::ChunkId;

#[path = "direct_eval.rs"]
mod direct_eval;

#[path = "func_params.rs"]
mod func_params;

#[path = "arguments_map.rs"]
mod arguments_map;

struct ParamPlan {
    slot: u8,
    pat: PatId,
    kind: ParamKind,
}

enum ParamKind {
    Simple,
    Default(ExprId),
    Rest(u16),
    Destructure,
}

fn stmt_terminates(arena: &AstArena, stmt: StmtId) -> bool {
    if stmt.is_none() {
        return false;
    }
    match &arena.stmt(stmt).kind {
        StmtKind::Return { .. } | StmtKind::Throw { .. } => true,
        StmtKind::Block { body } => arena
            .stmt_items(*body)
            .last()
            .is_some_and(|&inner| stmt_terminates(arena, inner)),
        StmtKind::If {
            consequent,
            alternate,
            ..
        } => {
            !alternate.is_none()
                && stmt_terminates(arena, *consequent)
                && stmt_terminates(arena, *alternate)
        }
        _ => false,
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

    fn prepare_window_base(&mut self, dst: u8, after: u16, span: Span) -> Result<u8, JsError> {
        let temp_start = self.ctx().locals_next + self.ctx().temp_live;
        if u16::from(dst) + 1 == temp_start {
            self.alloc_temps(after, span)?;
            return Ok(dst);
        }
        self.alloc_temps(1 + after, span)
    }

    fn prepare_call_base(&mut self, dst: u8, span: Span) -> Result<u8, JsError> {
        let temp_start = self.ctx().locals_next + self.ctx().temp_live;
        if u16::from(dst) + 1 == temp_start {
            return Ok(dst);
        }
        self.alloc_temp(span)
    }

    pub(crate) fn temps_fit(&self, count: u16) -> bool {
        let ctx = self.ctx();
        u32::from(ctx.locals_next) + u32::from(ctx.temp_live) + u32::from(count)
            <= u32::from(crate::compiler::emit::MAX_LOCAL_REG)
    }

    pub(crate) fn window_fits(&self, dst: u8, after: u16) -> bool {
        let ctx = self.ctx();
        let temp_start = u32::from(ctx.locals_next) + u32::from(ctx.temp_live);
        let needed = if u32::from(dst) + 1 == temp_start {
            temp_start + u32::from(after)
        } else {
            temp_start + 1 + u32::from(after)
        };
        needed <= u32::from(crate::compiler::emit::MAX_LOCAL_REG)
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
        let argc = arg_ids.len() as u16;
        let mut next = base + 2;
        for &arg in arg_ids {
            let reg = self.alloc_temp(span)?;
            debug_assert_eq!(reg, next);
            self.compile_expr_to(arg, reg)?;
            next += 1;
        }
        match slot {
            Some(slot) => self.emit_abc(Opcode::CallMethodIc, base, argc as u8, slot, span),
            None => self.emit_abc(Opcode::Call, base, argc as u8, 0, span),
        }
        Ok(())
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
                let slot = self.reusable_ic_slot(atom);
                if slot.is_none() {
                    let key_mark = self.temp_mark();
                    let key = self.alloc_temp(span)?;
                    self.emit_atom_key_const(atom, key, span)?;
                    self.emit_abc(Opcode::GetElem, base_reg, base_reg + 1, key, span);
                    self.free_temps(key_mark);
                }
                let arg_ids = self.arena.expr_items(step_args);
                let argc = arg_ids.len() as u16;
                let mut next = base_reg + 2;
                for &arg in arg_ids {
                    let reg = self.alloc_temp(span)?;
                    debug_assert_eq!(reg, next);
                    self.compile_expr_to(arg, reg)?;
                    next += 1;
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
            return self.emit_super_method_call(dst, atom, args, span);
        }
        let dynamic_callee = {
            let inner = crate::compiler::expr::unwrap_paren(self.arena, callee);
            if let ExprKind::Identifier(atom) = self.arena.expr(inner).kind {
                matches!(
                    self.resolve_name(atom)?,
                    crate::compiler::scope::Resolved::Dynamic { .. }
                )
            } else {
                false
            }
        };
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
            self.emit_undefined(base + 1, span);
            let mut next = base + 2;
            for &arg in arg_ids {
                let reg = self.alloc_temp(span)?;
                debug_assert_eq!(reg, next);
                self.compile_expr_to(arg, reg)?;
                next += 1;
            }
            if self.is_direct_eval_callee(callee) {
                let in_params = self.ctx().eval.in_params;
                let scope_const = self.record_eval_scope(in_params)?;
                let source = self.scope_source().unwrap_or(SCOPE_FROM_CLOSURE);
                let arg0 = u16::from(base) | (u16::from(source) << 8);
                let payload = u32::from(argc as u8)
                    | (u32::from(self.ctx().class_init) << 8)
                    | (u32::from(scope_const) << 16);
                self.emit_ext(ExtOp::CallDirectEval, arg0, payload, span);
            } else {
                self.emit_abc(Opcode::Call, base, argc as u8, 0, span);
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
        let payload = (base + 2) as u32 | ((argc as u32) << 8);
        self.emit_ext(ExtOp::CallSpread, base as u16, payload, span);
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
            let in_params = self.ctx().eval.in_params;
            let scope_const = self.record_eval_scope(in_params)?;
            let source = self.scope_source().unwrap_or(SCOPE_FROM_CLOSURE);
            let arg0 = u16::from(base) | (u16::from(source) << 8);
            let payload = u32::from(argc as u8)
                | (u32::from(self.ctx().class_init) << 8)
                | (u32::from(scope_const) << 16);
            self.emit_ext(ExtOp::CallDirectEval, arg0, payload, span);
        } else {
            self.emit_abc(Opcode::Call, base, argc as u8, 0, span);
        }
        Ok(())
    }

    fn is_direct_eval_callee(&self, mut callee: ExprId) -> bool {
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
        if self.args_have_spread(args) {
            self.emit_super_spread_call(dst, args, span)?;
        } else if !self.temps_fit(argc.max(1)) {
            let flat = self.alloc_temp(span)?;
            self.emit_argument_array(flat, arg_ids, span)?;
            let payload = u32::from(flat) | (1u32 << 16);
            self.emit_ext(ExtOp::SuperConstruct, dst as u16, payload, span);
        } else {
            let base = self.alloc_temps(argc.max(1), span)?;
            for (index, &arg) in arg_ids.iter().enumerate() {
                self.compile_expr_to(arg, base + index as u8)?;
            }
            let payload = base as u32 | ((argc as u32) << 8);
            self.emit_ext(ExtOp::SuperConstruct, dst as u16, payload, span);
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

impl<'a> Compiler<'a> {
    /// Compiles a function expression into `dst` via `NewClosure`.
    pub(crate) fn emit_function_expr(
        &mut self,
        expr: ExprId,
        func: FnId,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        if let Some(name) = self.arena.functions[func.0 as usize].name {
            let mark = self.temp_mark();
            let reg = self.alloc_temp(span)?;
            let name_scope = self.push_scope_frame(reg);
            self.bind_local(name, BindingKind::FunctionName, reg, 0, false, false)?;
            self.compile_closure_into(func, reg, span)?;
            self.emit_closure_default_name(expr, reg, span)?;
            self.emit_scope_close_if_captured(name_scope, reg, span);
            self.emit_mov(dst, reg, span);
            self.pop_scope_frame();
            self.free_temps(mark);
            return Ok(());
        }
        self.compile_closure_into(func, dst, span)?;
        self.emit_closure_default_name(expr, dst, span)
    }

    pub(crate) fn compile_closure_into(
        &mut self,
        fn_id: FnId,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        self.compile_closure_flags(fn_id, dst, 0, span)
    }

    pub(crate) fn compile_closure_flags(
        &mut self,
        fn_id: FnId,
        dst: u8,
        extra_flags: u16,
        span: Span,
    ) -> Result<(), JsError> {
        let parent = self.cur;
        let child_id = self.compile_child_function(fn_id, parent, extra_flags)?;
        let child_idx = self.push_child_chunk(child_id)?;
        self.emit_new_closure(dst, child_idx, span);
        Ok(())
    }

    pub(crate) fn compile_child_function(
        &mut self,
        fn_id: FnId,
        parent: usize,
        extra_flags: u16,
    ) -> Result<ChunkId, JsError> {
        let result = self.compile_function_chunk(fn_id, parent, extra_flags);
        if result.is_err() {
            self.funcs.truncate(parent + 1);
            self.cur = parent;
        }
        result
    }

    pub(crate) fn compile_child_empty_constructor(
        &mut self,
        parent: usize,
        derived: bool,
        fields: &[(PropKey, ExprId)],
        span: Span,
    ) -> Result<ChunkId, JsError> {
        let result = self.compile_empty_constructor(parent, derived, fields, span);
        if result.is_err() {
            self.funcs.truncate(parent + 1);
            self.cur = parent;
        }
        result
    }

    pub(crate) fn push_child_chunk(&mut self, chunk_id: ChunkId) -> Result<u16, JsError> {
        let f = self.ctx_mut();
        if f.child_chunks.len() >= u16::MAX as usize {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "child chunk table overflow",
            ));
        }
        let idx = f.child_chunks.len() as u16;
        f.child_chunks.push(chunk_id);
        Ok(idx)
    }

    pub(crate) fn compile_function_chunk(
        &mut self,
        fn_id: FnId,
        parent: usize,
        extra_flags: u16,
    ) -> Result<ChunkId, JsError> {
        let arena = self.arena;
        let func = &arena.functions[fn_id.0 as usize];
        let name = func.name.unwrap_or(Atom::INVALID);
        let params_range = func.params;
        let body_range = func.body;
        let expr_body = func.expr_body;
        let parent_strict = self.funcs[parent].strict;
        let strict = func.strict || parent_strict;
        let is_arrow = func.is_arrow;
        let is_async = func.is_async;
        let is_generator = func.is_generator;
        let span = func.span;
        let func_mentions_arguments = func.mentions_arguments;
        let func_has_direct_eval = func.has_direct_eval;
        let stores_new_target = !is_arrow && (func.mentions_new_target || func_has_direct_eval);
        let func_has_var = func.has_var;
        let param_pats = arena.pat_items(params_range);
        let body_stmts = arena.stmt_items(body_range);
        self.push_func(Some(parent), strict, is_arrow, name);
        self.ctx_mut().source_span = span;
        if !body_stmts.is_empty() || !expr_body.is_none() {
            self.reserve_shared_ic_slots();
        }
        let mut flags = extra_flags;
        if strict {
            flags |= ChunkFlags::STRICT;
        }
        if is_arrow {
            flags |= ChunkFlags::ARROW;
        }
        if is_generator {
            flags |= ChunkFlags::GENERATOR;
        }
        if is_async {
            flags |= ChunkFlags::ASYNC;
        }
        let scope_idx = self.push_scope_frame(0);
        self.ctx_mut().func_scope = scope_idx;
        if !is_arrow {
            self.bind_local(self.atom_this, BindingKind::Param, 0, 0, false, false)?;
        }
        let param_count = param_pats.len() as u16;
        let simple_params = param_pats
            .iter()
            .all(|&pat| matches!(arena.pat(pat).kind, PatKind::Ident(_)));
        let spill_params =
            simple_params && param_count > 63 && !func_mentions_arguments && !func_has_direct_eval;
        if param_count > 254 && !spill_params {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "too many function parameters",
            ));
        }
        self.ctx_mut().param_count = param_count;
        let mut plans: SmallVec<[ParamPlan; 8]> = SmallVec::with_capacity(param_pats.len());
        if spill_params {
            if param_count > 254 {
                let start_slot = param_count + 1;
                let f = self.ctx_mut();
                if f.wide_locals_next < start_slot {
                    f.wide_locals_next = start_slot;
                }
            }
            let mut copies: SmallVec<[(u8, u16); 256]> = SmallVec::new();
            for (index, &pat_id) in param_pats.iter().enumerate() {
                let PatKind::Ident(atom) = self.arena.pat(pat_id).kind else {
                    return Err(JsError::new(
                        ErrorKind::InternalError,
                        "too many function parameters",
                    ));
                };
                if index >= 255 {
                    let slot = (1 + index) as u16;
                    let f = self.ctx_mut();
                    if slot + 1 > f.max_regs {
                        f.max_regs = slot + 1;
                    }
                    self.bind_param_name_slot(atom, 0, Some(slot))?;
                    plans.push(ParamPlan {
                        slot: 0,
                        pat: pat_id,
                        kind: ParamKind::Simple,
                    });
                    continue;
                }
                let (reg, wide) = self.alloc_local_slot(span)?;
                if let Some(slot) = wide {
                    copies.push(((1 + index) as u8, slot));
                }
                self.bind_param_name_slot(atom, reg, wide)?;
                plans.push(ParamPlan {
                    slot: reg,
                    pat: pat_id,
                    kind: ParamKind::Simple,
                });
            }
            for &(src, slot) in &copies {
                self.emit_set_wide_local(src, slot, span);
            }
        } else {
            for &pat_id in param_pats {
                let slot = self.alloc_hidden_local(span)?;
                plans.push(ParamPlan {
                    slot,
                    pat: pat_id,
                    kind: ParamKind::Simple,
                });
            }
        }
        for (index, plan) in plans.iter_mut().enumerate() {
            let pat = plan.pat;
            let node = self.arena.pat(pat);
            if spill_params && matches!(node.kind, PatKind::Ident(_)) {
                continue;
            }
            match &node.kind {
                PatKind::Ident(atom) => {
                    plan.kind = ParamKind::Simple;
                    self.bind_param_name(*atom, plan.slot)?;
                }
                PatKind::Rest(inner) => {
                    plan.kind = ParamKind::Rest(index as u16);
                    let inner = *inner;
                    if let PatKind::Ident(atom) = self.arena.pat(inner).kind {
                        self.bind_param_name(atom, plan.slot)?;
                    } else {
                        self.bind_pattern_names_param(inner, span)?;
                    }
                }
                PatKind::Default { pat: inner, init } => {
                    plan.kind = ParamKind::Default(*init);
                    let inner = *inner;
                    if let PatKind::Ident(atom) = self.arena.pat(inner).kind {
                        self.bind_param_name(atom, plan.slot)?;
                    } else {
                        self.bind_pattern_names_param(inner, span)?;
                    }
                }
                _ => {
                    plan.kind = ParamKind::Destructure;
                    self.bind_pattern_names_param(pat, span)?;
                }
            }
        }
        let new_target_reg = self.bind_new_target(stores_new_target, span)?;
        let variable_object_reg =
            self.bind_variable_object(func_has_direct_eval && !strict, span)?;
        let separate = Self::has_parameter_expressions(&plans);
        let sloppy = !strict;
        let hoisted: SmallVec<[(Atom, BindingKind); 8]> = if func_has_var {
            collect_function_vars(arena, body_stmts, sloppy)
        } else {
            SmallVec::new()
        };
        let mut resets: SmallVec<[(u8, Option<u16>); 4]> = SmallVec::new();
        let mut lexicals = collect_block_lexicals(arena, body_stmts);
        let eval_atom = self.atom_eval;
        analyze_lexicals(arena, body_stmts, &mut lexicals, eval_atom);
        if !is_arrow && func_has_direct_eval {
            flags |= ChunkFlags::HAS_DYNAMIC_ENV;
        }
        let uses_arguments = !is_arrow && (func_mentions_arguments || func_has_direct_eval);
        if separate {
            let arguments_reg = self.bind_arguments_object(uses_arguments, span)?;
            if arguments_reg.is_some() {
                flags |= ChunkFlags::NEEDS_ARGUMENTS;
            }
            let emit_rest = arguments_reg.is_some();
            if !emit_rest {
                for plan in &plans {
                    if let ParamKind::Rest(leading) = plan.kind {
                        self.emit_ext(ExtOp::RestParams, plan.slot as u16, leading as u32, span);
                    }
                }
            }
            self.ctx_mut().flags = flags;
            let arguments_payload = if arguments_reg.is_some() && !separate && !strict && !is_arrow
            {
                self.arguments_map_payload(fn_id, &plans, span)?
            } else {
                0
            };
            self.emit_call_objects(
                arguments_reg,
                new_target_reg,
                variable_object_reg,
                arguments_payload,
                span,
            );
            self.push_variable_object_scope(variable_object_reg);
            self.emit_params_prologue(&plans, emit_rest, span)?;
            let param_values = self.param_binding_regs();
            let body_scope = self.push_scope_frame(self.ctx().locals_next as u8);
            self.ctx_mut().func_scope = body_scope;
            for (atom, kind) in hoisted {
                let (reg, wide) = self.alloc_local_slot(span)?;
                self.bind_local_slot(atom, kind, reg, wide, 0, false, false)?;
                if let Some(&(_, param_reg)) = param_values.iter().find(|(name, _)| *name == atom) {
                    match wide {
                        Some(slot) => self.emit_set_wide_local(param_reg, slot, span),
                        None => self.emit_mov(reg, param_reg, span),
                    }
                }
            }
            for decl in lexicals {
                if decl.kind == BindingKind::Function {
                    continue;
                }
                let needs_tdz = decl.needs_tdz;
                let (reg, wide) = self.alloc_local_slot(span)?;
                self.bind_local_slot(
                    decl.atom,
                    decl.kind,
                    reg,
                    wide,
                    decl.init_pos,
                    needs_tdz,
                    false,
                )?;
                if needs_tdz {
                    resets.push((reg, wide));
                }
            }
            for &(reg, wide) in resets.iter() {
                self.emit_reset_local(reg, wide, span)?;
            }
        } else {
            for (atom, kind) in hoisted {
                if self.local_binding(atom).is_some() {
                    continue;
                }
                let (reg, wide) = self.alloc_local_slot(span)?;
                self.bind_local_slot(atom, kind, reg, wide, 0, false, false)?;
            }
            for decl in lexicals {
                if decl.kind == BindingKind::Function || self.local_binding(decl.atom).is_some() {
                    continue;
                }
                let needs_tdz = decl.needs_tdz;
                let (reg, wide) = self.alloc_local_slot(span)?;
                self.bind_local_slot(
                    decl.atom,
                    decl.kind,
                    reg,
                    wide,
                    decl.init_pos,
                    needs_tdz,
                    false,
                )?;
                if needs_tdz {
                    resets.push((reg, wide));
                }
            }
            let arguments_reg = self.bind_arguments_object(uses_arguments, span)?;
            if arguments_reg.is_some() {
                flags |= ChunkFlags::NEEDS_ARGUMENTS;
            }
            self.ctx_mut().flags = flags;
            let arguments_payload = if arguments_reg.is_some() && !separate && !strict && !is_arrow
            {
                self.arguments_map_payload(fn_id, &plans, span)?
            } else {
                0
            };
            self.emit_call_objects(
                arguments_reg,
                new_target_reg,
                variable_object_reg,
                arguments_payload,
                span,
            );
            for &(reg, wide) in resets.iter() {
                self.emit_reset_local(reg, wide, span)?;
            }
            self.push_variable_object_scope(variable_object_reg);
            self.emit_params_prologue(&plans, arguments_reg.is_some(), span)?;
        }
        let mut func_decls: SmallVec<[(Atom, FnId); 4]> = SmallVec::new();
        if func_has_var {
            for &stmt in body_stmts {
                if let StmtKind::FunctionDecl { func } = &arena.stmt(stmt).kind
                    && let Some(atom) = arena.functions[func.0 as usize].name
                {
                    func_decls.push((atom, *func));
                }
            }
        }
        for (atom, func_id) in func_decls {
            self.emit_hoisted_function(atom, func_id, span)?;
        }
        if self.ctx().flags & ChunkFlags::CONSTRUCTOR != 0
            && !self.pending_instance_fields.is_empty()
        {
            let fields = std::mem::take(&mut self.pending_instance_fields);
            self.emit_instance_fields(&fields, span)?;
        }
        if !expr_body.is_none() {
            let mark = self.temp_mark();
            if let Some(reg) = self.try_direct_local(expr_body)? {
                self.emit_abx(Opcode::Return, reg, 0, span);
            } else {
                let dst = self.alloc_temp(span)?;
                self.compile_expr_to(expr_body, dst)?;
                self.emit_abx(Opcode::Return, dst, 0, span);
            }
            self.free_temps(mark);
        } else {
            self.compile_statements(body_stmts)?;
            if !body_stmts
                .last()
                .is_some_and(|&stmt| stmt_terminates(arena, stmt))
            {
                let mark = self.temp_mark();
                let dst = self.alloc_temp(span)?;
                self.emit_undefined(dst, span);
                self.emit_abx(Opcode::Return, dst, 0, span);
                self.free_temps(mark);
            }
        }
        self.finalize_function(params_range)
    }

    fn push_variable_object_scope(&mut self, reg: Option<u8>) {
        let Some(reg) = reg else { return };
        let cur = self.cur;
        self.funcs[cur]
            .dynamic_scopes
            .push(DynamicScope { reg, frame: 0 });
    }

    /// Builds a minimal constructor chunk for classes without an explicit ctor.
    pub(crate) fn compile_empty_constructor(
        &mut self,
        parent: usize,
        derived: bool,
        fields: &[(PropKey, ExprId)],
        span: Span,
    ) -> Result<ChunkId, JsError> {
        self.push_func(
            Some(parent),
            self.funcs[parent].strict,
            false,
            Atom::INVALID,
        );
        self.ctx_mut().source_span = span;
        let mut flags = if derived {
            ChunkFlags::DERIVED_CTOR
        } else {
            ChunkFlags::CONSTRUCTOR
        };
        if self.funcs[parent].strict {
            flags |= ChunkFlags::STRICT;
        }
        self.ctx_mut().flags = flags;
        let scope_idx = self.push_scope_frame(0);
        self.ctx_mut().func_scope = scope_idx;
        self.bind_local(self.atom_this, BindingKind::Param, 0, 0, false, false)?;
        if !derived && !fields.is_empty() {
            self.emit_instance_fields(fields, span)?;
        }
        let mark = self.temp_mark();
        let dst = self.alloc_temp(span)?;
        self.emit_undefined(dst, span);
        self.emit_abx(Opcode::Return, dst, 0, span);
        self.free_temps(mark);
        self.finalize_current()
    }

    pub(crate) fn emit_hoisted_function(
        &mut self,
        atom: Atom,
        func_id: FnId,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let tmp = self.alloc_temp(span)?;
        self.compile_closure_into(func_id, tmp, span)?;
        self.store_name(atom, tmp, span)?;
        self.free_temps(mark);
        Ok(())
    }

    /// Compiles the root script or module chunk.
    pub(crate) fn compile_root(
        &mut self,
        program: &Program,
        module: Option<ModulePart>,
        strict: bool,
    ) -> Result<ChunkId, JsError> {
        let name = self.atoms.intern(match module {
            Some(_) => "module",
            None => "script",
        });
        let strict_flag = strict || program.strict;
        self.push_func(None, strict_flag, false, name);
        self.ctx_mut().source_span = Span::new(0, u32::MAX);
        if !program.statements().is_empty() {
            self.reserve_shared_ic_slots();
        }
        let mut flags = 0u16;
        if strict_flag {
            flags |= ChunkFlags::STRICT;
        }
        self.ctx_mut().flags = flags;
        let scope_idx = self.push_scope_frame(0);
        self.ctx_mut().func_scope = scope_idx;
        self.bind_local(self.atom_this, BindingKind::Param, 0, 0, false, false)?;
        if let Some(part) = module {
            self.compile_module_root(program, part)?;
        } else {
            self.compile_script_root(program)?;
        }
        self.finalize_current()
    }

    fn compile_script_root(&mut self, program: &Program) -> Result<(), JsError> {
        let arena = self.arena;
        let stmts = program.statements();
        let span = Span::new(0, 0);
        let sloppy = !self.ctx().strict;
        let hoisted = collect_function_vars(arena, stmts, sloppy);
        for (atom, kind) in hoisted {
            if self.local_binding(atom).is_some() {
                continue;
            }
            self.bind_local(atom, kind, 0, 0, false, true)?;
            let idx = self.chunk_atom_idx(atom)?;
            self.emit_ext(ExtOp::DeclareGlobalVar, 0, idx as u32, span);
        }
        let lexicals = collect_block_lexicals(arena, stmts);
        for decl in lexicals {
            if decl.kind == BindingKind::Function || self.local_binding(decl.atom).is_some() {
                continue;
            }
            self.bind_local(decl.atom, decl.kind, 0, decl.init_pos, false, true)?;
            let idx = self.chunk_atom_idx(decl.atom)?;
            self.emit_ext(ExtOp::DeclareGlobalLex, 0, idx as u32, span);
        }
        let mut func_decls: SmallVec<[(Atom, FnId); 8]> = SmallVec::new();
        for &stmt in stmts.iter().rev() {
            if let StmtKind::FunctionDecl { func } = &arena.stmt(stmt).kind {
                let node = &arena.functions[func.0 as usize];
                if let Some(atom) = node.name
                    && !func_decls.iter().any(|&(name, _)| name == atom)
                {
                    func_decls.push((atom, *func));
                }
            }
        }
        for (atom, func_id) in func_decls.into_iter().rev() {
            self.emit_hoisted_global_function(atom, func_id, span)?;
        }
        self.compile_completion_body(stmts)
    }

    fn emit_hoisted_global_function(
        &mut self,
        atom: Atom,
        func_id: FnId,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let tmp = self.alloc_temp(span)?;
        self.compile_closure_into(func_id, tmp, span)?;
        let idx = self.chunk_atom_idx(atom)?;
        self.emit_ext(ExtOp::SetGlobalIc, tmp as u16, idx as u32, span);
        self.free_temps(mark);
        Ok(())
    }
}
