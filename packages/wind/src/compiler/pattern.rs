// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Destructuring binding and assignment codegen.

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::{Compiler, FixupKind};
use crate::compiler::expr::unwrap_paren;
use crate::compiler::scope::Resolved;
use crate::parser::PError as JsError;
use crate::error::Span;
use crate::parser::ast::*;

struct IterState {
    iter: u8,
    next: u8,
    done: u8,
}

impl<'a> Compiler<'a> {
    fn get_prop_ic(&mut self, dst: u8, obj: u8, atom: Atom, span: Span) -> Result<(), JsError> {
        let slot = self.ic_slot(atom).ok_or_else(|| {
            JsError::new(
                crate::error::ErrorKind::InternalError,
                "missing inline cache slot",
            )
        })?;
        self.emit_abc(Opcode::GetPropIc, dst, obj, slot, span);
        Ok(())
    }
    fn call0_into(&mut self, callee: u8, receiver: u8, dst: u8, span: Span) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let base = self.alloc_temps(2, span)?;
        self.emit_mov(base, callee, span);
        self.emit_mov(base + 1, receiver, span);
        self.emit_abc(Opcode::Call, base, 0, 0, span);
        self.emit_mov(dst, base, span);
        self.free_temps(mark);
        Ok(())
    }
    fn store_ident_value(&mut self, atom: Atom, value_reg: u8, span: Span) -> Result<(), JsError> {
        match self.resolve_name(atom)? {
            Resolved::Local { reg, .. } => self.emit_mov(reg, value_reg, span),
            Resolved::Upval { index, .. } => {
                self.emit_abx(Opcode::SetUpval, value_reg, index, span);
            }
            Resolved::Global => {
                let idx = self.chunk_atom_idx(atom)?;
                self.emit_ext(ExtOp::SetGlobalIc, value_reg as u16, idx as u32, span);
            }
        }
        Ok(())
    }

    fn emit_default_if_undefined(
        &mut self,
        init: ExprId,
        value_reg: u8,
        inferred_name: Option<Atom>,
        span: Span,
    ) -> Result<(), JsError> {
        let name = inferred_name.filter(|_| self.is_anonymous_function_definition(init));
        let skip = self.new_label();
        let mark = self.temp_mark();
        let cmp = self.alloc_temp(span)?;
        self.emit_load_prim(PrimKind::Undefined, cmp, span);
        self.emit_abc(Opcode::StrictEq, cmp, value_reg, cmp, span);
        self.emit_jmp_if_false_label(cmp, skip, span);
        self.compile_expr_to(init, value_reg)?;
        if let Some(atom) = name {
            let name_reg = self.alloc_temp(span)?;
            self.emit_atom_key_const(atom, name_reg, span)?;
            let name_atom = self.atoms.intern("name");
            let name_idx = self.chunk_atom_idx(name_atom)?;
            let payload = value_reg as u32 | ((name_reg as u32) << 8) | ((name_idx as u32) << 16);
            self.emit_ext(ExtOp::DefineDataProp, 0, payload, span);
        }
        self.bind_label(skip);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_require_object_coercible(&mut self, value_reg: u8, span: Span) -> Result<(), JsError> {
        let ok = self.new_label();
        self.emit_ext_nullish_jump(ExtOp::JmpIfNotNullish, value_reg, ok, span);
        self.emit_ext(ExtOp::ToObject, value_reg as u16, value_reg as u32, span);
        self.bind_label(ok);
        Ok(())
    }
    /// Binds a declaration/parameter pattern from a register value.
    pub(crate) fn bind_pattern_from_reg(
        &mut self,
        pat: PatId,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        if pat.is_none() {
            return Ok(());
        }
        let node = self.arena.pat(pat);
        match &node.kind {
            PatKind::Ident(atom) => self.store_ident_value(*atom, value_reg, span),
            PatKind::Default { pat: inner, init } => {
                let (inner, init) = (*inner, *init);
                let name = match self.arena.pat(inner).kind {
                    PatKind::Ident(atom) if !inner.is_none() => Some(atom),
                    _ => None,
                };
                self.emit_default_if_undefined(init, value_reg, name, span)?;
                self.bind_pattern_from_reg(inner, value_reg, span)
            }
            PatKind::Rest(inner) => self.bind_pattern_from_reg(*inner, value_reg, span),
            PatKind::Array { elems } => self.bind_array_pattern(*elems, value_reg, span),
            PatKind::Object { props } => self.bind_object_pattern(*props, value_reg, span),
        }
    }
    fn bind_array_pattern(
        &mut self,
        elems: Range,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        let items = arena.pat_items(elems);
        let iter = self.emit_get_iterator(value_reg, span)?;
        let mut rest: Option<PatId> = None;
        for &item in items {
            if !item.is_none() && matches!(self.arena.pat(item).kind, PatKind::Rest(_)) {
                rest = Some(item);
                break;
            }
            let mark = self.temp_mark();
            let val = self.alloc_temp(span)?;
            self.emit_iter_step(&iter, val, span)?;
            if !item.is_none() {
                self.bind_pattern_from_reg(item, val, span)?;
            }
            self.free_temps(mark);
        }
        if let Some(rest_pat) = rest {
            let inner = match self.arena.pat(rest_pat).kind {
                PatKind::Rest(inner) => inner,
                _ => PatId::NONE,
            };
            let mark = self.temp_mark();
            let array = self.alloc_temp(span)?;
            self.emit_ext(ExtOp::NewArray, array as u16, 0, span);
            self.collect_iter_rest(array, &iter, span)?;
            self.bind_pattern_from_reg(inner, array, span)?;
            self.free_temps(mark);
        }
        self.emit_iter_close(&iter, span)?;
        Ok(())
    }

    fn emit_get_iterator(&mut self, source: u8, span: Span) -> Result<IterState, JsError> {
        let iter = self.alloc_hidden_local(span)?;
        let next = self.alloc_hidden_local(span)?;
        let done = self.alloc_hidden_local(span)?;
        self.emit_bool(false, done, span);
        let mark = self.temp_mark();
        let symbol_atom = self.atoms.intern("Symbol");
        let symbol_idx = self.chunk_atom_idx(symbol_atom)?;
        let global = self.alloc_temp(span)?;
        self.emit_abx(Opcode::GetGlobalIc, global, symbol_idx, span);
        let sym = self.alloc_temp(span)?;
        let iter_atom = self.atoms.intern("iterator");
        self.get_prop_ic(sym, global, iter_atom, span)?;
        let method = self.alloc_temp(span)?;
        self.emit_abc(Opcode::GetElem, method, source, sym, span);
        self.call0_into(method, source, iter, span)?;
        let next_atom = self.atoms.intern("next");
        self.get_prop_ic(next, iter, next_atom, span)?;
        self.free_temps(mark);
        Ok(IterState { iter, next, done })
    }

    fn emit_iter_step(&mut self, iter: &IterState, val_reg: u8, span: Span) -> Result<(), JsError> {
        self.emit_undefined(val_reg, span);
        let skip = self.new_label();
        self.emit_jmp_if_true_label(iter.done, skip, span);
        let mark = self.temp_mark();
        let step = self.alloc_temp(span)?;
        self.call0_into(iter.next, iter.iter, step, span)?;
        let done_atom = self.atoms.intern("done");
        let done_val = self.alloc_temp(span)?;
        self.get_prop_ic(done_val, step, done_atom, span)?;
        let not_done = self.new_label();
        let finished = self.new_label();
        self.emit_jmp_if_false_label(done_val, not_done, span);
        self.emit_bool(true, iter.done, span);
        self.emit_jmp_label(finished, span);
        self.bind_label(not_done);
        let value_atom = self.atoms.intern("value");
        self.get_prop_ic(val_reg, step, value_atom, span)?;
        self.bind_label(finished);
        self.free_temps(mark);
        self.bind_label(skip);
        Ok(())
    }

    fn emit_iter_close(&mut self, iter: &IterState, span: Span) -> Result<(), JsError> {
        let skip = self.new_label();
        self.emit_jmp_if_true_label(iter.done, skip, span);
        let mark = self.temp_mark();
        let return_atom = self.atoms.intern("return");
        let ret = self.alloc_temp(span)?;
        self.get_prop_ic(ret, iter.iter, return_atom, span)?;
        let skip_call = self.new_label();
        self.emit_ext_nullish_jump(ExtOp::JmpIfNullish, ret, skip_call, span);
        self.call0_into(ret, iter.iter, ret, span)?;
        self.bind_label(skip_call);
        self.emit_bool(true, iter.done, span);
        self.free_temps(mark);
        self.bind_label(skip);
        Ok(())
    }

    fn collect_iter_rest(
        &mut self,
        array: u8,
        iter: &IterState,
        span: Span,
    ) -> Result<(), JsError> {
        let loop_label = self.new_label();
        let done = self.new_label();
        self.bind_label(loop_label);
        let mark = self.temp_mark();
        let val = self.alloc_temp(span)?;
        self.emit_iter_step(iter, val, span)?;
        self.emit_jmp_if_true_label(iter.done, done, span);
        self.emit_array_push(array, val, span)?;
        self.free_temps(mark);
        self.emit_jmp_label(loop_label, span);
        self.bind_label(done);
        Ok(())
    }

    fn emit_array_push(&mut self, array: u8, val: u8, span: Span) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let win = self.alloc_temps(3, span)?;
        let atom = self.atom_push;
        if let Some(slot) = self.ic_slot(atom) {
            self.emit_abc(Opcode::GetPropIc, win, array, slot, span);
        } else {
            let key = self.alloc_temp(span)?;
            self.emit_atom_key_const(atom, key, span)?;
            self.emit_abc(Opcode::GetElem, win, array, key, span);
        }
        self.emit_mov(win + 1, array, span);
        self.emit_mov(win + 2, val, span);
        self.emit_abc(Opcode::Call, win, 1, 0, span);
        self.free_temps(mark);
        Ok(())
    }

    fn bind_object_pattern(
        &mut self,
        props: Range,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        self.emit_require_object_coercible(value_reg, span)?;
        let arena = self.arena;
        let entries = arena.pat_props(props);
        let mut excluded: SmallVec<[Atom; 4]> = SmallVec::new();
        for prop in entries {
            match prop {
                PatProp::KeyValue { key, value } => {
                    let (key, value) = (*key, *value);
                    if let Some(atom) = self.pat_key_atom(key)? {
                        excluded.push(atom);
                    }
                    let out = self.pat_get_into_temp(value_reg, key, span)?;
                    self.bind_pattern_from_reg(value, out, span)?;
                }
                PatProp::Shorthand { name, init } => {
                    let (name, init) = (*name, *init);
                    excluded.push(name);
                    let out = self.pat_get_into_temp(value_reg, PropKey::Ident(name), span)?;
                    if !init.is_none() {
                        self.emit_default_if_undefined(init, out, Some(name), span)?;
                    }
                    self.store_ident_value(name, out, span)?;
                }
                PatProp::Rest(rest) => {
                    let rest = *rest;
                    let rest_obj = self.pat_object_rest(value_reg, &excluded, span)?;
                    self.bind_pattern_from_reg(rest, rest_obj, span)?;
                }
            }
        }
        Ok(())
    }

    fn pat_get_into_temp(&mut self, obj: u8, key: PropKey, span: Span) -> Result<u8, JsError> {
        let _ = self.temp_mark();
        let out = self.alloc_temp(span)?;
        match key {
            PropKey::Computed(expr) => {
                let key_reg = self.alloc_temp(span)?;
                self.compile_expr_to(expr, key_reg)?;
                self.emit_abc(Opcode::GetElem, out, obj, key_reg, span);
            }
            other => {
                let atom = self
                    .pat_key_atom(other)?
                    .ok_or_else(|| JsError::new(crate::error::ErrorKind::InternalError, "key"))?;
                self.get_prop_ic(out, obj, atom, span)?;
            }
        }
        Ok(out)
    }

    fn pat_object_rest(&mut self, obj: u8, excluded: &[Atom], span: Span) -> Result<u8, JsError> {
        let mark = self.temp_mark();
        let rest = self.alloc_temp(span)?;
        self.emit_abx(Opcode::NewObject, rest, 0, span);
        let iter = self.alloc_hidden_local(span)?;
        self.emit_ext(ExtOp::ForInStart, iter as u16, obj as u32, span);
        let loop_label = self.new_label();
        let done = self.new_label();
        self.bind_label(loop_label);
        let key = self.alloc_temp(span)?;
        let pc = self.ctx().code.len();
        self.emit_ext(
            ExtOp::ForInNext,
            (key as u16) | ((iter as u16) << 8),
            0,
            span,
        );
        self.add_fixup(pc, done, FixupKind::ExtRel24);
        let skip = self.new_label();
        for atom in excluded {
            let mark2 = self.temp_mark();
            let lit = self.alloc_temp(span)?;
            self.emit_atom_key_const(*atom, lit, span)?;
            let cmp = self.alloc_temp(span)?;
            self.emit_abc(Opcode::StrictEq, cmp, key, lit, span);
            self.emit_jmp_if_true_label(cmp, skip, span);
            self.free_temps(mark2);
        }
        let val = self.alloc_temp(span)?;
        self.emit_abc(Opcode::GetElem, val, obj, key, span);
        self.emit_abc(Opcode::SetElem, rest, key, val, span);
        self.bind_label(skip);
        self.emit_jmp_label(loop_label, span);
        self.bind_label(done);
        let _ = mark;
        Ok(rest)
    }

    fn pat_key_atom(&mut self, key: PropKey) -> Result<Option<Atom>, JsError> {
        Ok(match key {
            PropKey::Ident(atom) | PropKey::Private(atom) => Some(atom),
            PropKey::String(id) => {
                let text = self.strings.to_lossy_string(id);
                Some(self.atoms.intern(&text))
            }
            PropKey::Number(n) => Some(self.atoms.intern(&format!("{}", n))),
            PropKey::Computed(_) => None,
        })
    }

    /// Destructuring assignment to an Array/Object expression target.
    pub(crate) fn assign_destructure_expr(
        &mut self,
        target: ExprId,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let node_kind = &self.arena.expr(target).kind;
        match node_kind {
            ExprKind::Array { elems } => {
                let elems = *elems;
                self.assign_array_pattern(elems, value_reg, span)
            }
            ExprKind::Object { props } => {
                let props = *props;
                self.assign_object_pattern(props, value_reg, span)
            }
            _ => self.assign_target_value(target, value_reg, span),
        }
    }

    fn assign_array_pattern(
        &mut self,
        elems: Range,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let items: Vec<Option<ExprId>> = self
            .arena
            .array_elems(elems)
            .iter()
            .map(|e| match e {
                ArrayElem::Hole => None,
                ArrayElem::Expr(expr) => Some(*expr),
            })
            .collect();
        let iter = self.emit_get_iterator(value_reg, span)?;
        for item in items {
            let mark = self.temp_mark();
            let val = self.alloc_temp(span)?;
            let Some(elem) = item else {
                self.emit_iter_step(&iter, val, span)?;
                self.free_temps(mark);
                continue;
            };
            if let ExprKind::Spread { arg } = self.arena.expr(elem).kind {
                let array = self.alloc_temp(span)?;
                self.emit_ext(ExtOp::NewArray, array as u16, 0, span);
                self.collect_iter_rest(array, &iter, span)?;
                self.assign_target_value(arg, array, span)?;
                self.free_temps(mark);
                break;
            }
            self.emit_iter_step(&iter, val, span)?;
            if let ExprKind::Assign {
                op: AssignOp::Assign,
                target,
                value,
            } = self.arena.expr(elem).kind
            {
                let name = match self.arena.expr(unwrap_paren(self.arena, target)).kind {
                    ExprKind::Identifier(atom) => Some(atom),
                    _ => None,
                };
                self.emit_default_if_undefined(value, val, name, span)?;
                self.assign_target_value(target, val, span)?;
            } else {
                self.assign_target_value(elem, val, span)?;
            }
            self.free_temps(mark);
        }
        self.emit_iter_close(&iter, span)?;
        Ok(())
    }

    fn assign_object_pattern(
        &mut self,
        props: Range,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        self.emit_require_object_coercible(value_reg, span)?;
        let arena = self.arena;
        let entries = arena.prop_items(props);
        for &prop_id in entries {
            self.assign_prop_item(prop_id, value_reg, span)?;
        }
        Ok(())
    }

    fn assign_prop_item(
        &mut self,
        prop_id: PropId,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        enum Action {
            Value(PropKey, ExprId),
            Cover(Atom, ExprId),
            Spread(ExprId),
            Skip,
        }
        let action = match &self.arena.props[prop_id.0 as usize] {
            PropAst::Init { key, value, .. } => Action::Value(*key, *value),
            PropAst::CoverInitialized { name, init } => Action::Cover(*name, *init),
            PropAst::Spread { arg } => Action::Spread(*arg),
            PropAst::Method { .. } => Action::Skip,
        };
        match action {
            Action::Value(key, value) => {
                let mark = self.temp_mark();
                let val = self.pat_get_into_temp(value_reg, key, span)?;
                if let ExprKind::Assign {
                    op: AssignOp::Assign,
                    target,
                    value: init,
                } = self.arena.expr(value).kind
                {
                    let name = match self.arena.expr(unwrap_paren(self.arena, target)).kind {
                        ExprKind::Identifier(atom) => Some(atom),
                        _ => None,
                    };
                    self.emit_default_if_undefined(init, val, name, span)?;
                    self.assign_target_value(target, val, span)?;
                } else {
                    self.assign_target_value(value, val, span)?;
                }
                self.free_temps(mark);
                Ok(())
            }
            Action::Cover(name, init) => {
                let mark = self.temp_mark();
                let val = self.pat_get_into_temp(value_reg, PropKey::Ident(name), span)?;
                self.emit_default_if_undefined(init, val, Some(name), span)?;
                self.store_ident_value(name, val, span)?;
                self.free_temps(mark);
                Ok(())
            }
            Action::Spread(arg) => {
                let mark = self.temp_mark();
                let rest = self.pat_object_rest(value_reg, &[], span)?;
                self.assign_target_value(arg, rest, span)?;
                self.free_temps(mark);
                Ok(())
            }
            Action::Skip => Ok(()),
        }
    }

    fn assign_target_value(
        &mut self,
        target: ExprId,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let kind = &self.arena.expr(target).kind;
        if matches!(kind, ExprKind::Array { .. } | ExprKind::Object { .. }) {
            return self.assign_destructure_expr(target, value_reg, span);
        }
        self.assign_target_from_reg(target, value_reg, span)
    }
}

/// Prepared left-hand-side target with any receiver/key temporaries live.
enum LValue {
    Local { reg: u8 },
    Upval { index: u16 },
    Global { atom: Atom },
    Prop { obj: u8, ic: Option<u8>, atom: Atom },
    Elem { obj: u8, key: u8 },
    Private { obj: u8, atom: Atom },
}

fn is_pure_leaf(arena: &AstArena, expr: ExprId) -> bool {
    if expr.is_none() {
        return true;
    }
    let id = unwrap_paren(arena, expr);
    matches!(
        arena.expr(id).kind,
        ExprKind::Identifier(_)
            | ExprKind::Number(_)
            | ExprKind::String(_)
            | ExprKind::Boolean(_)
            | ExprKind::Null
            | ExprKind::This
            | ExprKind::BigInt(_)
            | ExprKind::RegExp { .. }
            | ExprKind::Function(_)
            | ExprKind::Arrow(_)
    )
}

fn compound_binary(op: AssignOp) -> Option<BinaryOp> {
    Some(match op {
        AssignOp::Add => BinaryOp::Add,
        AssignOp::Sub => BinaryOp::Sub,
        AssignOp::Mul => BinaryOp::Mul,
        AssignOp::Div => BinaryOp::Div,
        AssignOp::Mod => BinaryOp::Mod,
        AssignOp::Exp => BinaryOp::Exp,
        AssignOp::Shl => BinaryOp::Shl,
        AssignOp::Shr => BinaryOp::Shr,
        AssignOp::Ushr => BinaryOp::Ushr,
        AssignOp::BitAnd => BinaryOp::BitAnd,
        AssignOp::BitOr => BinaryOp::BitOr,
        AssignOp::BitXor => BinaryOp::BitXor,
        _ => return None,
    })
}

impl<'a> Compiler<'a> {
    pub(crate) fn emit_assign(
        &mut self,
        dst: u8,
        op: AssignOp,
        target: ExprId,
        value: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let target = unwrap_paren(self.arena, target);
        if matches!(
            self.arena.expr(target).kind,
            ExprKind::Array { .. } | ExprKind::Object { .. }
        ) {
            let mark = self.temp_mark();
            let tmp = self.alloc_temp(span)?;
            self.compile_expr_to(value, tmp)?;
            let result = self.assign_destructure_expr(target, tmp, span);
            if result.is_ok() {
                self.emit_mov(dst, tmp, span);
            }
            self.free_temps(mark);
            return result;
        }
        if op == AssignOp::Assign {
            return self.emit_plain_assign(dst, target, value, span);
        }
        if matches!(op, AssignOp::And | AssignOp::Or | AssignOp::Nullish) {
            return self.emit_logical_assign(dst, op, target, value, span);
        }
        let binary = compound_binary(op).ok_or_else(|| {
            JsError::new(
                crate::error::ErrorKind::InternalError,
                "unsupported compound assignment",
            )
        })?;
        if let ExprKind::Identifier(atom) = self.arena.expr(target).kind
            && let Resolved::Local { reg, .. } = self.resolve_name(atom)?
        {
            if let Some(imm) = self.compound_imm(binary, value) {
                self.emit_abci(Opcode::AddIntImm, reg, reg, imm, span);
                self.emit_mov(dst, reg, span);
                return Ok(());
            }
            let mark = self.temp_mark();
            let right = self.operand_reg(value)?.0;
            self.emit_binary_regs(reg, binary, reg, right, span);
            self.emit_mov(dst, reg, span);
            self.free_temps(mark);
            return Ok(());
        }
        let mark = self.temp_mark();
        let lv = self.prepare_lvalue(target, span, false)?;
        let old = self.alloc_temp(span)?;
        self.load_lvalue(&lv, old, span)?;
        let right = self.operand_reg(value)?.0;
        let new_reg = self.alloc_temp(span)?;
        self.emit_binary_regs(new_reg, binary, old, right, span);
        self.store_lvalue(&lv, new_reg, span)?;
        self.emit_mov(dst, new_reg, span);
        self.free_temps(mark);
        Ok(())
    }

    pub(crate) fn emit_discard_assign(
        &mut self,
        target: ExprId,
        op: AssignOp,
        value: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let target = unwrap_paren(self.arena, target);
        if matches!(
            self.arena.expr(target).kind,
            ExprKind::Array { .. } | ExprKind::Object { .. }
        ) {
            let mark = self.temp_mark();
            let tmp = self.alloc_temp(span)?;
            self.compile_expr_to(value, tmp)?;
            let result = self.assign_destructure_expr(target, tmp, span);
            self.free_temps(mark);
            return result;
        }
        if let ExprKind::Identifier(atom) = self.arena.expr(target).kind
            && let Resolved::Local { reg, .. } = self.resolve_name(atom)?
        {
            if op == AssignOp::Assign {
                return self.compile_expr_to(value, reg);
            }
            if matches!(op, AssignOp::And | AssignOp::Or | AssignOp::Nullish) {
                return self.emit_logical_assign(reg, op, target, value, span);
            }
            if let Some(binary) = compound_binary(op) {
                if let Some(imm) = self.compound_imm(binary, value) {
                    self.emit_abci(Opcode::AddIntImm, reg, reg, imm, span);
                    return Ok(());
                }
                let mark = self.temp_mark();
                let right = self.operand_reg(value)?.0;
                self.emit_binary_regs(reg, binary, reg, right, span);
                self.free_temps(mark);
                return Ok(());
            }
        }
        if op == AssignOp::Assign {
            let mark = self.temp_mark();
            let lv = self.prepare_lvalue(target, span, is_pure_leaf(self.arena, value))?;
            let result = match self.try_direct_local(value)? {
                Some(reg) => self.store_lvalue(&lv, reg, span),
                None => {
                    let tmp = self.alloc_temp(span)?;
                    let compiled = self.compile_expr_to(value, tmp);
                    if compiled.is_ok() {
                        self.store_lvalue(&lv, tmp, span)
                    } else {
                        compiled
                    }
                }
            };
            self.free_temps(mark);
            return result;
        }
        let mark = self.temp_mark();
        let dst = self.alloc_temp(span)?;
        let result = self.emit_assign(dst, op, target, value, span);
        self.free_temps(mark);
        result
    }

    fn compound_imm(&mut self, binary: BinaryOp, value: ExprId) -> Option<i8> {
        if !matches!(binary, BinaryOp::Add | BinaryOp::Sub) {
            return None;
        }
        let folded = self.fold_expr(value)?;
        let v = crate::compiler::module::folded_number_i8(&folded)?;
        if binary == BinaryOp::Add {
            return Some(v);
        }
        let neg = -(v as i16);
        if neg >= i8::MIN as i16 && neg <= i8::MAX as i16 {
            Some(neg as i8)
        } else {
            None
        }
    }

    fn emit_plain_assign(
        &mut self,
        dst: u8,
        target: ExprId,
        value: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        if let ExprKind::Identifier(atom) = self.arena.expr(target).kind {
            match self.resolve_name(atom)? {
                Resolved::Local {
                    reg,
                    kind,
                    init_pos,
                    needs_tdz,
                } => {
                    let at = self.arena.expr(target).span.start;
                    if needs_tdz && kind.is_lexical() && at < init_pos {
                        self.emit_check_tdz(reg, span);
                    }
                    self.compile_expr_to(value, reg)?;
                    self.emit_mov(dst, reg, span);
                    return Ok(());
                }
                Resolved::Upval { index, .. } => {
                    self.compile_expr_to(value, dst)?;
                    self.emit_abx(Opcode::SetUpval, dst, index, span);
                    return Ok(());
                }
                Resolved::Global => {
                    self.compile_expr_to(value, dst)?;
                    let atom_idx = self.chunk_atom_idx(atom)?;
                    self.emit_ext(ExtOp::SetGlobalIc, dst as u16, atom_idx as u32, span);
                    return Ok(());
                }
            }
        }
        let mark = self.temp_mark();
        let lv = self.prepare_lvalue(target, span, is_pure_leaf(self.arena, value))?;
        let result = self.compile_expr_to(value, dst);
        if result.is_ok() {
            self.store_lvalue(&lv, dst, span)?;
        }
        self.free_temps(mark);
        result
    }

    fn emit_logical_assign(
        &mut self,
        dst: u8,
        op: AssignOp,
        target: ExprId,
        value: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let end = self.new_label();
        let mark = self.temp_mark();
        let lv = self.prepare_lvalue(target, span, false)?;
        self.load_lvalue(&lv, dst, span)?;
        match op {
            AssignOp::And => self.emit_jmp_if_false_label(dst, end, span),
            AssignOp::Or => self.emit_jmp_if_true_label(dst, end, span),
            _ => self.emit_ext_nullish_jump(ExtOp::JmpIfNotNullish, dst, end, span),
        }
        self.compile_expr_to(value, dst)?;
        self.store_lvalue(&lv, dst, span)?;
        self.bind_label(end);
        self.free_temps(mark);
        Ok(())
    }

    pub(crate) fn assign_target_from_reg(
        &mut self,
        target: ExprId,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let lv = self.prepare_lvalue(target, span, false)?;
        let result = self.store_lvalue(&lv, value_reg, span);
        self.free_temps(mark);
        result
    }

    fn prepare_lvalue(
        &mut self,
        target: ExprId,
        span: Span,
        allow_direct: bool,
    ) -> Result<LValue, JsError> {
        let node = self.arena.expr(target);
        match &node.kind {
            ExprKind::Identifier(atom) => match self.resolve_name(*atom)? {
                Resolved::Local { reg, .. } => Ok(LValue::Local { reg }),
                Resolved::Upval { index, .. } => Ok(LValue::Upval { index }),
                Resolved::Global => Ok(LValue::Global { atom: *atom }),
            },
            ExprKind::Member {
                object, property, ..
            } => {
                let immutable_object = (self.ctx().flags & ChunkFlags::DERIVED_CTOR) == 0
                    && matches!(
                        self.arena.expr(unwrap_paren(self.arena, *object)).kind,
                        ExprKind::This
                    );
                let obj = match allow_direct || immutable_object {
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
                            Ok(LValue::Prop {
                                obj,
                                ic: Some(slot),
                                atom: *atom,
                            })
                        } else {
                            let key = self.alloc_temp(span)?;
                            self.emit_atom_key_const(*atom, key, span)?;
                            Ok(LValue::Elem { obj, key })
                        }
                    }
                    MemberProp::Private(atom) => Ok(LValue::Private { obj, atom: *atom }),
                    MemberProp::Expr(key_expr) => {
                        let key_allow = allow_direct && is_pure_leaf(self.arena, *key_expr);
                        let key = match key_allow {
                            true => self.try_direct_local(*key_expr)?,
                            false => None,
                        };
                        let key = match key {
                            Some(reg) => reg,
                            None => {
                                let tmp = self.alloc_temp(span)?;
                                self.compile_expr_to(*key_expr, tmp)?;
                                tmp
                            }
                        };
                        Ok(LValue::Elem { obj, key })
                    }
                }
            }
            _ => Err(JsError::syntax("invalid assignment target", node.span)),
        }
    }

    pub(crate) fn emit_atom_key_const(
        &mut self,
        atom: Atom,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let text = self.atoms.resolve(atom).unwrap_or("");
        let mut units: SmallVec<[u16; 32]> = SmallVec::new();
        units.extend(text.encode_utf16());
        let value = self.string_const_value(&units);
        self.emit_const_value(dst, value, span)
    }

    fn load_lvalue(&mut self, lv: &LValue, dst: u8, span: Span) -> Result<(), JsError> {
        match lv {
            LValue::Local { reg } => self.emit_mov(dst, *reg, span),
            LValue::Upval { index } => self.emit_abx(Opcode::GetUpval, dst, *index, span),
            LValue::Global { atom } => {
                let idx = self.chunk_atom_idx(*atom)?;
                self.emit_abx(Opcode::GetGlobalIc, dst, idx, span);
            }
            LValue::Prop { obj, ic, .. } => match ic {
                Some(slot) => self.emit_abc(Opcode::GetPropIc, dst, *obj, *slot, span),
                None => {
                    return Err(JsError::new(
                        crate::error::ErrorKind::InternalError,
                        "missing ic slot for property load",
                    ));
                }
            },
            LValue::Elem { obj, key } => self.emit_abc(Opcode::GetElem, dst, *obj, *key, span),
            LValue::Private { obj, atom } => {
                let idx = self.chunk_atom_idx(*atom)?;
                let payload = *obj as u32 | ((idx as u32) << 8);
                self.emit_ext(ExtOp::GetPrivate, dst as u16, payload, span);
            }
        }
        Ok(())
    }

    fn store_lvalue(&mut self, lv: &LValue, value: u8, span: Span) -> Result<(), JsError> {
        match lv {
            LValue::Local { reg } => self.emit_mov(*reg, value, span),
            LValue::Upval { index } => self.emit_abx(Opcode::SetUpval, value, *index, span),
            LValue::Global { atom } => {
                let idx = self.chunk_atom_idx(*atom)?;
                self.emit_ext(ExtOp::SetGlobalIc, value as u16, idx as u32, span);
            }
            LValue::Prop { obj, ic, atom } => match ic {
                Some(slot) => self.emit_abc(Opcode::SetPropIc, *obj, value, *slot, span),
                None => return self.emit_set_prop_dynamic(*obj, value, *atom, span),
            },
            LValue::Elem { obj, key } => {
                self.emit_abc(Opcode::SetElem, *obj, *key, value, span);
            }
            LValue::Private { obj, atom } => {
                let idx = self.chunk_atom_idx(*atom)?;
                let payload = *obj as u32 | ((value as u32) << 8) | ((idx as u32) << 16);
                self.emit_ext(ExtOp::SetPrivate, 0, payload, span);
            }
        }
        Ok(())
    }

    pub(crate) fn emit_update(
        &mut self,
        dst: u8,
        op: UpdateOp,
        prefix: bool,
        arg: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let imm: i8 = match op {
            UpdateOp::Increment => 1,
            UpdateOp::Decrement => -1,
        };
        let target = unwrap_paren(self.arena, arg);
        if let ExprKind::Identifier(atom) = self.arena.expr(target).kind
            && let Resolved::Local { reg, .. } = self.resolve_name(atom)?
        {
            return self.emit_update_local(dst, reg, imm, prefix, span);
        }
        let mark = self.temp_mark();
        let lv = self.prepare_lvalue(target, span, false)?;
        let old = self.alloc_temp(span)?;
        self.load_lvalue(&lv, old, span)?;
        let new_reg = self.alloc_temp(span)?;
        self.emit_abci(Opcode::AddIntImm, new_reg, old, imm, span);
        self.store_lvalue(&lv, new_reg, span)?;
        if prefix {
            self.emit_mov(dst, new_reg, span);
        } else {
            self.emit_mov(dst, old, span);
        }
        self.free_temps(mark);
        Ok(())
    }

    fn emit_update_local(
        &mut self,
        dst: u8,
        reg: u8,
        imm: i8,
        prefix: bool,
        span: Span,
    ) -> Result<(), JsError> {
        if prefix {
            self.emit_abci(Opcode::AddIntImm, reg, reg, imm, span);
            self.emit_mov(dst, reg, span);
            return Ok(());
        }
        if dst == reg {
            self.emit_abci(Opcode::AddIntImm, reg, reg, imm, span);
            return Ok(());
        }
        self.emit_mov(dst, reg, span);
        self.emit_abci(Opcode::AddIntImm, reg, reg, imm, span);
        Ok(())
    }
}
