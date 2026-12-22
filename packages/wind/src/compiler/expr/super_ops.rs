// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `super` operations, function name inference, and shared call helpers.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::scope::{Binding, BindingKind, Resolved};
use crate::error::{ErrorKind, Span};
use crate::parser::PError as JsError;
use crate::parser::ast::*;

mod update;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExcludedKey {
    Atom(Atom),
    Reg(u8),
}

fn immutable_assign(kind: BindingKind) -> super::ImmutableAssign {
    match kind {
        BindingKind::Const => super::ImmutableAssign::Const,
        BindingKind::FunctionName => super::ImmutableAssign::FunctionName,
        _ => super::ImmutableAssign::Mutable,
    }
}

impl<'a> Compiler<'a> {
    pub(crate) fn emit_load_named_global(
        &mut self,
        dst: u8,
        name: &str,
        span: Span,
    ) -> Result<(), JsError> {
        let atom = self.atoms.intern(name);
        let idx = self.chunk_atom_idx(atom)?;
        self.emit_abx(Opcode::GetGlobalIc, dst, idx, span);
        Ok(())
    }

    pub(crate) fn emit_raise_type_error(&mut self, span: Span) -> Result<(), JsError> {
        self.emit_throw_named_error("TypeError", span)
    }

    pub(crate) fn emit_throw_reference_error(&mut self, span: Span) -> Result<(), JsError> {
        self.emit_throw_named_error("ReferenceError", span)
    }

    /// Evaluates a call assignment target for its side effects, then throws the web-compat
    /// ReferenceError without evaluating the right side. Returns false for non-Call targets.
    pub(crate) fn call_target_throws(
        &mut self,
        target: ExprId,
        span: Span,
    ) -> Result<bool, JsError> {
        let unwrapped = super::unwrap_paren(self.arena, target);
        if !matches!(self.arena.expr(unwrapped).kind, ExprKind::Call { .. }) {
            return Ok(false);
        }
        let mark = self.temp_mark();
        let tmp = self.alloc_temp(span)?;
        let result = self.compile_expr_to(target, tmp);
        self.free_temps(mark);
        result?;
        self.emit_throw_reference_error(span)?;
        Ok(true)
    }

    fn emit_throw_named_error(&mut self, name: &str, span: Span) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let base = self.alloc_temps(2, span)?;
        let ctor = self.alloc_temp(span)?;
        self.emit_load_named_global(ctor, name, span)?;
        self.emit_mov(base, ctor, span);
        self.emit_undefined(base + 1, span);
        self.emit_abc(Opcode::Call, base, 0, 0, span);
        self.emit_ext(ExtOp::Throw, base as u16, 0, span);
        self.free_temps(mark);
        Ok(())
    }

    // SetFunctionName is an internal definition, not a call through the page's
    // replaceable Object.defineProperty. Only the name itself needs a temporary.
    pub(crate) fn emit_define_function_name(
        &mut self,
        value_reg: u8,
        name: Atom,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let text = self.alloc_temp(span)?;
        self.emit_atom_key_const(name, text, span)?;
        let key = self.atoms.intern("name");
        let index = self.chunk_atom_idx(key)?;
        let payload = u32::from(value_reg) | (u32::from(text) << 8) | (u32::from(index) << 16);
        self.emit_ext(ExtOp::DefineDataProp, DEFINE_FUNCTION_NAME, payload, span);
        self.free_temps(mark);
        Ok(())
    }

    pub(crate) fn emit_closure_default_name(
        &mut self,
        expr: ExprId,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let id = super::unwrap_paren(self.arena, expr);
        match &self.arena.expr(id).kind {
            ExprKind::Class(class) => {
                let named = self.arena.classes[class.0 as usize].name;
                if named.is_some() || !self.is_anonymous_function_definition(expr) {
                    return Ok(());
                }
            }
            _ => return Ok(()),
        }
        let atom = self.atoms.intern("");
        self.emit_define_function_name(dst, atom, span)
    }

    /// Throws a TypeError unless `reg` holds an object.
    pub(crate) fn emit_check_object(&mut self, reg: u8, span: Span) {
        self.emit_ext(ExtOp::CheckObject, u16::from(reg), 0, span);
    }

    fn super_this_uninitialized(&self, at: u32) -> bool {
        if (self.ctx().flags & ChunkFlags::DERIVED_CTOR) == 0 {
            return false;
        }
        let span = self.ctx().source_span;
        self.arena.exprs.iter().all(|expr| {
            expr.span.start < span.start
                || expr.span.start >= at
                || !matches!(&expr.kind, ExprKind::Call { callee, .. }
                    if matches!(self.arena.expr(*callee).kind, ExprKind::Super))
        })
    }

    fn emit_super_receiver(&mut self, recv: u8, span: Span) -> Result<(), JsError> {
        if self.super_this_uninitialized(span.start) {
            self.emit_throw_reference_error(span)?;
        }
        self.emit_this(recv, span)
    }

    fn emit_key_register(
        &mut self,
        property: MemberProp,
        span: Span,
    ) -> Result<(u8, bool), JsError> {
        let key = self.alloc_temp(span)?;
        match property {
            MemberProp::Ident(atom) => {
                self.emit_atom_key_const(atom, key, span)?;
                Ok((key, false))
            }
            MemberProp::Private(_) => Err(JsError::syntax("invalid super private name", span)),
            MemberProp::Expr(expr) => {
                self.compile_expr_to(expr, key)?;
                Ok((key, true))
            }
        }
    }

    fn emit_super_get(&mut self, dst: u8, base: u8, key: u8, recv: u8, span: Span) {
        let payload = u32::from(base) | (u32::from(key) << 8) | (u32::from(recv) << 16);
        self.emit_ext(ExtOp::GetSuperElem, u16::from(dst), payload, span);
    }

    fn emit_super_set(&mut self, base: u8, key: u8, value: u8, recv: u8, span: Span) {
        let payload = u32::from(base) | (u32::from(key) << 8) | (u32::from(recv) << 16);
        self.emit_ext(ExtOp::SetSuperElem, u16::from(value), payload, span);
    }

    fn emit_super_lvalue(
        &mut self,
        property: MemberProp,
        span: Span,
    ) -> Result<(u8, u8, u8), JsError> {
        let recv = self.alloc_temp(span)?;
        self.emit_super_receiver(recv, span)?;
        let key = self.alloc_temp(span)?;
        if let MemberProp::Expr(expr) = property {
            self.compile_expr_to(expr, key)?;
        } else {
            let (k, _) = self.emit_key_register(property, span)?;
            self.emit_mov(key, k, span);
        }
        let base = self.alloc_temp(span)?;
        self.emit_ext(ExtOp::GetSuperBase, base as u16, 0, span);
        Ok((recv, base, key))
    }

    fn emit_super_member_get(
        &mut self,
        dst: u8,
        property: MemberProp,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        if let MemberProp::Ident(atom) = property {
            let recv = self.alloc_temp(span)?;
            self.emit_super_receiver(recv, span)?;
            let idx = self.chunk_atom_idx(atom)?;
            let payload = recv as u32 | ((idx as u32) << 8);
            self.emit_ext(ExtOp::GetSuperProp, dst as u16, payload, span);
        } else {
            let (recv, base, key) = self.emit_super_lvalue(property, span)?;
            self.emit_super_get(dst, base, key, recv, span);
        }
        self.free_temps(mark);
        Ok(())
    }

    pub(crate) fn emit_super_member_expr(
        &mut self,
        dst: u8,
        property: MemberProp,
        span: Span,
    ) -> Result<(), JsError> {
        self.emit_super_member_get(dst, property, span)
    }

    /// Puts `super[property]` into `base` and `this` into `base + 1`.
    pub(crate) fn emit_super_callee(
        &mut self,
        base: u8,
        property: MemberProp,
        span: Span,
    ) -> Result<(), JsError> {
        if let MemberProp::Ident(_) = property {
            self.emit_super_member_get(base, property, span)?;
            return self.emit_super_receiver(base + 1, span);
        }
        let mark = self.temp_mark();
        let (recv, super_base, key) = self.emit_super_lvalue(property, span)?;
        self.emit_mov(base + 1, recv, span);
        self.emit_super_get(base, super_base, key, base + 1, span);
        self.free_temps(mark);
        Ok(())
    }

    pub(crate) fn emit_super_call_method(
        &mut self,
        dst: u8,
        property: MemberProp,
        args: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let arg_ids = self.arena.expr_items(args);
        let argc = arg_ids.len() as u16;
        let has_spread = self.args_have_spread(args);
        let mark = self.temp_mark();
        if !self.temps_fit(argc.saturating_add(2)) {
            let base = self.alloc_temps(3, span)?;
            self.emit_super_callee(base, property, span)?;
            self.emit_argument_array(base + 2, arg_ids, span)?;
            let payload = u32::from(base + 2) | (1u32 << 8) | (1u32 << 16);
            self.emit_ext(ExtOp::CallSpread, u16::from(base), payload, span);
            self.emit_mov(dst, base, span);
            self.free_temps(mark);
            return Ok(());
        }
        let base = self.alloc_temps(2 + argc, span)?;
        self.emit_super_callee(base, property, span)?;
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
        } else {
            self.emit_abc(Opcode::Call, base, argc as u8, 0, span);
        }
        self.emit_mov(dst, base, span);
        self.free_temps(mark);
        Ok(())
    }

    pub(crate) fn lookup_binding_info(&self, atom: Atom) -> Option<Binding> {
        let mut cursor = Some(self.cur);
        while let Some(index) = cursor {
            if let Some(binding) = self.find_in_func_scopes(index, atom) {
                return Some(binding);
            }
            cursor = self.funcs.get(index).and_then(|ctx| ctx.parent);
        }
        None
    }

    pub(crate) fn global_lexical_tdz(&self, atom: Atom, at: u32) -> bool {
        let Some(binding) = self.lookup_binding_info(atom) else {
            return false;
        };
        binding.global
            && binding.kind.is_lexical()
            && binding.owner == self.cur
            && at < binding.init_pos
    }

    /// Checks a global lexical binding when the assignment runs from a nested function.
    pub(crate) fn emit_global_lexical_tdz_check(
        &mut self,
        atom: Atom,
        span: Span,
    ) -> Result<(), JsError> {
        let Some(binding) = self.lookup_binding_info(atom) else {
            return Ok(());
        };
        // Modules leave out the positions of their bindings. An import among them cannot be
        // assigned even before it has a value, so the error has to stay a `TypeError`.
        let of_module = binding.kind == BindingKind::Const && binding.init_pos == 0;
        if !binding.global || !binding.kind.is_lexical() || of_module || binding.owner == self.cur {
            return Ok(());
        }
        self.emit_global_check(atom, span)
    }

    /// Reads a global, which throws if it has no value yet. The position alone cannot tell: the
    /// default in `let {a, b = (a = 1)} = x` stands before the end of the declaration of `a`.
    pub(crate) fn emit_global_check(&mut self, atom: Atom, span: Span) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let tmp = self.alloc_temp(span)?;
        let idx = self.chunk_atom_idx(atom)?;
        self.emit_abx(Opcode::GetGlobalIc, tmp, idx, span);
        self.free_temps(mark);
        Ok(())
    }

    pub(crate) fn emit_object_rest(
        &mut self,
        source: u8,
        excluded: &[ExcludedKey],
        span: Span,
    ) -> Result<u8, JsError> {
        // The second largest size, since most patterns leave only a few properties.
        // Both objects would otherwise need a second allocation for the first one.
        const ROOM: u16 = 2 << 14;
        let rest = self.alloc_temp(span)?;
        self.emit_abx(Opcode::NewObject, rest, ROOM, span);
        let mark = self.temp_mark();
        let mut payload = u32::from(source);
        if !excluded.is_empty() {
            // A pattern can exclude more names than fit in a register window.
            // This private set only needs own keys, so each key doubles as its value.
            let set = self.alloc_temp(span)?;
            self.emit_abx(Opcode::NewObject, set, ROOM, span);
            let literal = self.alloc_temp(span)?;
            for item in excluded {
                let key = match *item {
                    ExcludedKey::Atom(atom) => {
                        self.emit_atom_key_const(atom, literal, span)?;
                        literal
                    }
                    ExcludedKey::Reg(reg) => reg,
                };
                let data = u32::from(set) | (u32::from(key) << 8) | (u32::from(key) << 16);
                self.emit_ext(ExtOp::DefineComputedProp, 0, data, span);
            }
            payload |= u32::from(set) << 8;
        }
        self.emit_ext(ExtOp::CopyDataProps, u16::from(rest), payload, span);
        self.free_temps(mark);
        Ok(rest)
    }

    pub(crate) fn emit_delete_super(
        &mut self,
        dst: u8,
        property: MemberProp,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let recv = self.alloc_temp(span)?;
        self.emit_super_receiver(recv, span)?;
        if matches!(property, MemberProp::Expr(_)) {
            let _ = self.emit_key_register(property, span)?;
        }
        self.emit_throw_reference_error(span)?;
        self.emit_bool(true, dst, span);
        self.free_temps(mark);
        Ok(())
    }

    /// Compiles an assignment whose target is a `super` property reference.
    pub(crate) fn emit_super_assign(
        &mut self,
        dst: u8,
        op: AssignOp,
        property: MemberProp,
        value: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let (recv, base, key) = self.emit_super_lvalue(property, span)?;
        if op == AssignOp::Assign {
            let rhs = self.alloc_temp(span)?;
            self.compile_expr_to(value, rhs)?;
            self.emit_super_set(base, key, rhs, recv, span);
            self.emit_mov(dst, rhs, span);
            self.free_temps(mark);
            return Ok(());
        }
        if matches!(op, AssignOp::And | AssignOp::Or | AssignOp::Nullish) {
            let old = self.alloc_temp(span)?;
            self.emit_super_get(old, base, key, recv, span);
            let end = self.new_label();
            match op {
                AssignOp::And => self.emit_jmp_if_false_label(old, end, span),
                AssignOp::Or => self.emit_jmp_if_true_label(old, end, span),
                _ => {
                    self.emit_ext_nullish_jump(ExtOp::JmpIfNotNullish, old, end, span);
                }
            }
            let rhs = self.alloc_temp(span)?;
            self.compile_expr_to(value, rhs)?;
            self.emit_super_set(base, key, rhs, recv, span);
            self.emit_mov(dst, rhs, span);
            let done = self.new_label();
            self.emit_jmp_label(done, span);
            self.bind_label(end);
            self.emit_mov(dst, old, span);
            self.bind_label(done);
            self.free_temps(mark);
            return Ok(());
        }
        let binary = super::compound_binary(op).ok_or_else(|| {
            JsError::new(ErrorKind::InternalError, "unsupported super assignment")
        })?;
        let old = self.alloc_temp(span)?;
        self.emit_super_get(old, base, key, recv, span);
        let rhs = self.alloc_temp(span)?;
        self.compile_expr_to(value, rhs)?;
        let new_reg = self.alloc_temp(span)?;
        self.emit_binary_regs(new_reg, binary, old, rhs, span);
        self.emit_super_set(base, key, new_reg, recv, span);
        self.emit_mov(dst, new_reg, span);
        self.free_temps(mark);
        Ok(())
    }
}

impl<'a> Compiler<'a> {
    pub(crate) fn pat_key_atom(&mut self, key: PropKey) -> Result<Option<Atom>, JsError> {
        Ok(match key {
            PropKey::Ident(atom) | PropKey::Private(atom) => Some(atom),
            PropKey::String(id) => {
                let text = self.strings.name(id);
                Some(self.atoms.intern(&text))
            }
            PropKey::Number(n) => {
                let text = crate::builtins::number_ops::number_to_string(n, 10);
                Some(self.atoms.intern(&text))
            }
            PropKey::Computed(_) => None,
        })
    }

    pub(crate) fn resolve_prop_key(
        &mut self,
        key: PropKey,
        span: Span,
    ) -> Result<ExcludedKey, JsError> {
        match key {
            PropKey::Computed(expr) => {
                let reg = self.alloc_hidden_local(span)?;
                self.compile_expr_to(expr, reg)?;
                self.emit_ext(ExtOp::ToPropertyKey, reg as u16, reg as u32, span);
                Ok(ExcludedKey::Reg(reg))
            }
            other => {
                let atom = self
                    .pat_key_atom(other)?
                    .ok_or_else(|| JsError::new(ErrorKind::InternalError, "key"))?;
                Ok(ExcludedKey::Atom(atom))
            }
        }
    }

    pub(crate) fn get_keyed_value(
        &mut self,
        dst: u8,
        obj: u8,
        key: ExcludedKey,
        span: Span,
    ) -> Result<(), JsError> {
        match key {
            ExcludedKey::Atom(atom) => self.emit_get_prop_atom(dst, obj, atom, span),
            ExcludedKey::Reg(reg) => {
                self.emit_abc(Opcode::GetElem, dst, obj, reg, span);
                Ok(())
            }
        }
    }

    pub(crate) fn assign_target_from_reg(
        &mut self,
        target: ExprId,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let lv = self.prepare_lvalue(target, span, None)?;
        let result = self.store_lvalue(&lv, value_reg, span);
        self.free_temps(mark);
        result
    }

    /// Evaluates the parts of an assignment target. `value` is the only code that runs before
    /// the store; without it, every part is copied in case something changes a local.
    pub(crate) fn prepare_lvalue(
        &mut self,
        target: ExprId,
        span: Span,
        value: Option<ExprId>,
    ) -> Result<super::LValue, JsError> {
        let node = self.arena.expr(super::unwrap_paren(self.arena, target));
        match &node.kind {
            ExprKind::Identifier(atom) => self.prepare_name(*atom, node.span.start, span),
            ExprKind::Member {
                object, property, ..
            } if matches!(self.arena.expr(*object).kind, ExprKind::Super) => {
                let (recv, base, key) = self.emit_super_lvalue(*property, span)?;
                Ok(super::LValue::Super { recv, base, key })
            }
            ExprKind::Member {
                object, property, ..
            } => {
                let immutable_object = (self.ctx().flags & ChunkFlags::DERIVED_CTOR) == 0
                    && matches!(
                        self.arena
                            .expr(super::unwrap_paren(self.arena, *object))
                            .kind,
                        ExprKind::This
                    );
                let key_changes_object = match *property {
                    MemberProp::Expr(key) => self.may_change_local(*object, key)?,
                    _ => false,
                };
                let direct = !key_changes_object && self.stays_until_store(*object, value)?;
                let obj = match direct || immutable_object {
                    true => self.try_direct_local(*object)?,
                    false => None,
                };
                let obj = match obj {
                    Some(reg) => reg,
                    None => {
                        let tmp = self.alloc_temp(span)?;
                        self.compile_expr_to(*object, tmp)?;
                        tmp
                    }
                };
                match property {
                    MemberProp::Ident(atom) => {
                        if let Some(slot) = self.ic_slot(*atom) {
                            Ok(super::LValue::Prop {
                                obj,
                                ic: Some(slot),
                                atom: *atom,
                            })
                        } else {
                            let key = self.alloc_temp(span)?;
                            self.emit_atom_key_const(*atom, key, span)?;
                            Ok(super::LValue::Elem { obj, key })
                        }
                    }
                    MemberProp::Private(atom) => Ok(super::LValue::Private { obj, atom: *atom }),
                    MemberProp::Expr(key_expr) => {
                        let direct = match self.stays_until_store(*key_expr, value)? {
                            true => self.try_direct_local(*key_expr)?,
                            false => None,
                        };
                        let key = match direct {
                            Some(reg) => reg,
                            None => {
                                let key = self.alloc_temp(span)?;
                                self.compile_expr_to(*key_expr, key)?;
                                key
                            }
                        };
                        Ok(super::LValue::Elem { obj, key })
                    }
                }
            }
            _ => Err(JsError::syntax("invalid assignment target", node.span)),
        }
    }

    fn stays_until_store(&mut self, part: ExprId, value: Option<ExprId>) -> Result<bool, JsError> {
        match value {
            Some(value) => Ok(!self.may_change_local(part, value)?),
            None => Ok(false),
        }
    }

    /// Finds the variable that an assignment in front of position `at` names.
    /// One that has no value yet cannot be assigned either.
    pub(crate) fn prepare_name(
        &mut self,
        atom: Atom,
        at: u32,
        span: Span,
    ) -> Result<super::LValue, JsError> {
        let Resolved::Dynamic { depth } = self.resolve_name(atom)? else {
            return self.prepare_static_name(atom, at, span);
        };
        let scope = self.alloc_temp(span)?;
        self.emit_find_scope(atom, depth, scope, span)?;
        let mut fallback = None;
        self.emit_scope_branch(
            scope,
            span,
            |_| Ok(()),
            |this| {
                fallback = Some(this.prepare_static_name(atom, at, span)?);
                Ok(())
            },
        )?;
        let fallback = fallback
            .ok_or_else(|| JsError::new(ErrorKind::InternalError, "missing static fallback"))?;
        Ok(super::LValue::Dynamic {
            scope,
            atom,
            fallback: Box::new(fallback),
        })
    }

    fn prepare_static_name(
        &mut self,
        atom: Atom,
        at: u32,
        span: Span,
    ) -> Result<super::LValue, JsError> {
        match self.resolve_static(atom)? {
            Resolved::Local {
                reg,
                kind,
                init_pos,
                needs_tdz,
            } => {
                if needs_tdz && kind.has_tdz() && at < init_pos {
                    self.emit_check_tdz(reg, span);
                }
                Ok(super::LValue::Local {
                    reg,
                    immutable: immutable_assign(kind),
                })
            }
            Resolved::WideLocal {
                slot,
                kind,
                init_pos,
                needs_tdz,
            } => {
                self.check_wide_local_tdz(slot, kind, init_pos, needs_tdz, at, span)?;
                Ok(super::LValue::WideLocal {
                    slot,
                    immutable: immutable_assign(kind),
                })
            }
            Resolved::Upval {
                index,
                kind,
                init_pos,
                needs_tdz,
            } => {
                if needs_tdz && kind.has_tdz() && at < init_pos {
                    self.emit_check_upval_tdz(index, span)?;
                }
                Ok(super::LValue::Upval {
                    index,
                    immutable: immutable_assign(kind),
                })
            }
            Resolved::Global => {
                if self.global_lexical_tdz(atom, at) {
                    self.emit_global_check(atom, span)?;
                }
                let immutable = self
                    .lookup_binding_info(atom)
                    .map_or(super::ImmutableAssign::Mutable, |binding| {
                        immutable_assign(binding.kind)
                    });
                Ok(super::LValue::Global { atom, immutable })
            }
            Resolved::Dynamic { .. } => Err(JsError::new(
                ErrorKind::InternalError,
                "static name resolved dynamically",
            )),
        }
    }

    pub(crate) fn load_lvalue(
        &mut self,
        lv: &super::LValue,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        match lv {
            super::LValue::Dynamic {
                scope,
                atom,
                fallback,
            } => {
                return self.emit_scope_branch(
                    *scope,
                    span,
                    |this| this.emit_scope_get(dst, *scope, *atom, span),
                    |this| this.load_lvalue(fallback, dst, span),
                );
            }
            super::LValue::Local { reg, .. } => self.emit_mov(dst, *reg, span),
            super::LValue::WideLocal { slot, .. } => {
                self.emit_get_wide_local(dst, *slot, span);
            }
            super::LValue::Upval { index, .. } => {
                self.emit_abx(Opcode::GetUpval, dst, *index, span)
            }
            super::LValue::Global { atom, .. } => {
                let idx = self.chunk_atom_idx(*atom)?;
                self.emit_abx(Opcode::GetGlobalIc, dst, idx, span);
            }
            super::LValue::Prop { obj, ic, .. } => match ic {
                Some(slot) => self.emit_abc(Opcode::GetPropIc, dst, *obj, *slot, span),
                None => {
                    return Err(JsError::new(
                        ErrorKind::InternalError,
                        "missing ic slot for property load",
                    ));
                }
            },
            super::LValue::Elem { obj, key } => {
                self.emit_abc(Opcode::GetElemRef, dst, *obj, *key, span);
            }
            super::LValue::Private { obj, atom } => {
                self.emit_private_get(dst, *obj, *atom, span)?;
            }
            super::LValue::Super { recv, base, key } => {
                self.emit_super_get(dst, *base, *key, *recv, span);
            }
        }
        Ok(())
    }

    pub(crate) fn store_lvalue(
        &mut self,
        lv: &super::LValue,
        value: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let immutable = match lv {
            super::LValue::Local { immutable, .. }
            | super::LValue::WideLocal { immutable, .. }
            | super::LValue::Upval { immutable, .. }
            | super::LValue::Global { immutable, .. } => *immutable,
            _ => super::ImmutableAssign::Mutable,
        };
        if let super::LValue::Global { atom, .. } = lv {
            self.emit_global_lexical_tdz_check(*atom, span)?;
        }
        if immutable == super::ImmutableAssign::Const
            || (immutable == super::ImmutableAssign::FunctionName && self.ctx().strict)
        {
            return self.emit_raise_type_error(span);
        }
        if immutable == super::ImmutableAssign::FunctionName {
            return Ok(());
        }
        match lv {
            super::LValue::Dynamic {
                scope,
                atom,
                fallback,
            } => {
                return self.emit_scope_branch(
                    *scope,
                    span,
                    |this| this.emit_scope_set(value, *scope, *atom, span),
                    |this| this.store_lvalue(fallback, value, span),
                );
            }
            super::LValue::Local { reg, .. } => self.emit_mov(*reg, value, span),
            super::LValue::WideLocal { slot, .. } => {
                self.emit_set_wide_local(value, *slot, span);
            }
            super::LValue::Upval { index, .. } => {
                self.emit_abx(Opcode::SetUpval, value, *index, span)
            }
            super::LValue::Global { atom, .. } => {
                let idx = self.chunk_atom_idx(*atom)?;
                self.emit_ext(ExtOp::SetGlobalIc, value as u16, idx as u32, span);
            }
            super::LValue::Prop { obj, ic, atom } => match ic {
                Some(slot) => self.emit_abc(Opcode::SetPropIc, *obj, value, *slot, span),
                None => return self.emit_set_prop_dynamic(*obj, value, *atom, span),
            },
            super::LValue::Elem { obj, key } => {
                self.emit_abc(Opcode::SetElem, *obj, *key, value, span);
            }
            super::LValue::Private { obj, atom } => {
                self.emit_private_set(*obj, *atom, value, span)?;
            }
            super::LValue::Super { recv, base, key } => {
                self.emit_super_set(*base, *key, value, *recv, span);
            }
        }
        Ok(())
    }
}
