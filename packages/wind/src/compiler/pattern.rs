// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Destructuring binding and assignment codegen.

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::expr::super_ops::ExcludedKey;
use crate::compiler::expr::{ImmutableAssign, LValue, TargetUse, unwrap_paren};
use crate::compiler::scope::{BindingKind, Resolved};
use crate::parser::PError as JsError;
use crate::error::Span;
use crate::parser::ast::*;

mod assign;

#[derive(Clone, Copy)]
pub(super) struct IterState {
    iter: u8,
    next: u8,
    done: u8,
}

fn immutable_assign(kind: BindingKind) -> ImmutableAssign {
    match kind {
        BindingKind::Const => ImmutableAssign::Const,
        BindingKind::FunctionName => ImmutableAssign::FunctionName,
        _ => ImmutableAssign::Mutable,
    }
}

fn keep_locals(excluded: &[ExcludedKey], saved: u16) -> u16 {
    excluded
        .iter()
        .filter_map(|key| match *key {
            ExcludedKey::Reg(reg) => Some(u16::from(reg) + 1),
            ExcludedKey::Atom(_) => None,
        })
        .fold(saved, u16::max)
}

impl<'a> Compiler<'a> {
    #[optimize(size)]
    pub(super) fn emit_default_if_undefined(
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
            self.emit_define_function_name(value_reg, atom, span)?;
        }
        self.bind_label(skip);
        self.free_temps(mark);
        Ok(())
    }

    pub(super) fn identifier_name(&self, expr: ExprId) -> Option<Atom> {
        match self.arena.expr(expr).kind {
            ExprKind::Identifier(atom) => Some(atom),
            _ => None,
        }
    }

    fn destructure_target(&self, expr: ExprId) -> (ExprId, Option<ExprId>) {
        if let ExprKind::Assign {
            op: AssignOp::Assign,
            target,
            value,
        } = self.arena.expr(expr).kind
        {
            (target, Some(value))
        } else {
            (expr, None)
        }
    }

    #[optimize(size)]
    fn prepare_optional_lvalue(
        &mut self,
        target: ExprId,
        span: Span,
    ) -> Result<Option<LValue>, JsError> {
        if matches!(
            self.arena.expr(unwrap_paren(self.arena, target)).kind,
            ExprKind::Array { .. } | ExprKind::Object { .. }
        ) {
            return Ok(None);
        }
        Ok(Some(self.prepare_lvalue(
            target,
            span,
            TargetUse::Unknown,
        )?))
    }

    fn store_target_value(
        &mut self,
        target: ExprId,
        lv: Option<LValue>,
        val: u8,
        span: Span,
    ) -> Result<(), JsError> {
        match lv {
            Some(lv) => self.store_lvalue(&lv, val, span),
            None => self.assign_target_value(target, val, span),
        }
    }

    fn named_key(&mut self, key: PropKey) -> Option<Atom> {
        match key {
            PropKey::Ident(atom) => Some(atom),
            PropKey::String(id) => {
                let text = self.arena.strings.to_lossy_string(id);
                Some(self.atoms.intern(&text))
            }
            _ => None,
        }
    }

    /// Throws when an object pattern whose first key is `key` gets null or undefined.
    fn emit_require_object_coercible(&mut self, value_reg: u8, key: Option<Atom>, span: Span) {
        let ok = self.new_label();
        self.emit_ext_nullish_jump(ExtOp::JmpIfNotNullish, value_reg, ok, span);
        let key = key.and_then(|key| self.chunk_atom_idx(key).ok());
        let key = key.map_or(0, |index| u32::from(index) + 1);
        let payload = KnownError::NullPattern as u32 | key << 16;
        self.emit_ext(ExtOp::Throw, u16::from(value_reg), payload, span);
        self.bind_label(ok);
    }
    /// Binds a declaration/parameter pattern from a register value.
    #[optimize(size)]
    pub(crate) fn bind_pattern_from_reg(
        &mut self,
        pat: PatId,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        if pat.is_none() {
            return Ok(());
        }
        let _guard = crate::nesting::guard()?;
        let node = self.arena.pat(pat);
        match &node.kind {
            PatKind::Ident(atom) => self.store_name(*atom, value_reg, span),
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

    /// Looks up where a `with` scope holds the name that `pat` binds. That comes before the value,
    /// because a getter or an iterator can change it.
    #[optimize(size)]
    fn element_scope(&mut self, pat: PatId, span: Span) -> Result<Option<(Atom, u8)>, JsError> {
        if pat.is_none() {
            return Ok(None);
        }
        let name = match self.arena.pat(pat).kind {
            PatKind::Default { pat, .. } => pat,
            _ => pat,
        };
        if name.is_none() {
            return Ok(None);
        }
        let PatKind::Ident(atom) = self.arena.pat(name).kind else {
            return Ok(None);
        };
        let scope = self.find_target_scope(atom, span)?;
        Ok(scope.map(|scope| (atom, scope)))
    }

    fn bind_element(
        &mut self,
        pat: PatId,
        scope: Option<(Atom, u8)>,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let Some((atom, scope)) = scope else {
            return self.bind_pattern_from_reg(pat, value_reg, span);
        };
        if let PatKind::Default { init, .. } = self.arena.pat(pat).kind {
            self.emit_default_if_undefined(init, value_reg, Some(atom), span)?;
        }
        self.store_in_scope(atom, Some(scope), value_reg, span)
    }

    #[optimize(size)]
    fn try_unpack_array_target(&mut self, items: &[PatId]) -> Result<Option<(u8, u8)>, JsError> {
        if items.is_empty() || items.len() > 255 {
            return Ok(None);
        }
        let mut first: Option<u8> = None;
        for (i, &item) in items.iter().enumerate() {
            if item.is_none() {
                return Ok(None);
            }
            let PatKind::Ident(atom) = self.arena.pat(item).kind else {
                return Ok(None);
            };
            let Resolved::Local { reg, .. } = self.resolve_name(atom)? else {
                return Ok(None);
            };
            if i == 0 {
                first = Some(reg);
            } else if Some(reg) != first.and_then(|r| r.checked_add(i as u8)) {
                return Ok(None);
            }
        }
        Ok(first.map(|first| (first, items.len() as u8)))
    }

    #[optimize(size)]
    fn bind_array_pattern(
        &mut self,
        elems: Range,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        let items = arena.pat_items(elems);
        let unpack_after = if let Some((first_reg, count)) = self.try_unpack_array_target(items)? {
            let arg0 = u16::from(value_reg) | (u16::from(first_reg) << 8);
            let one_shot_eval = count == 1
                && self.funcs.iter().any(|f| f.eval.eval_script.is_some())
                && (self.ctx().flags & (ChunkFlags::GENERATOR | ChunkFlags::ASYNC)) == 0
                && self.ctx().name.is_invalid();
            if one_shot_eval {
                self.emit_ext(ExtOp::UnpackArray, arg0, u32::from(count) << 24, span);
                return Ok(());
            }
            let after = self.new_label();
            let pc = self.ctx().code.len();
            self.emit_ext(ExtOp::UnpackArray, arg0, u32::from(count) << 24, span);
            self.add_fixup(pc, after, crate::compiler::emit::FixupKind::ExtRel24);
            Some(after)
        } else {
            None
        };
        let iter = self.emit_get_iterator(value_reg, span)?;
        let handler = self.emit_iter_open(span)?;
        let saved_locals = self.ctx().locals_next;
        let saved_wide = self.ctx().wide_locals_next;
        let mut rest: Option<PatId> = None;
        for &item in items {
            if !item.is_none() && matches!(self.arena.pat(item).kind, PatKind::Rest(_)) {
                rest = Some(item);
                break;
            }
            let mark = self.temp_mark();
            let scope = self.element_scope(item, span)?;
            let val = self.alloc_temp(span)?;
            self.emit_iter_step(&iter, val, span)?;
            self.bind_element(item, scope, val, span.point())?;
            self.free_temps(mark);
            self.restore_locals(saved_locals, saved_wide);
        }
        if let Some(rest_pat) = rest {
            let inner = match self.arena.pat(rest_pat).kind {
                PatKind::Rest(inner) => inner,
                _ => PatId::NONE,
            };
            let mark = self.temp_mark();
            let scope = self.element_scope(inner, span)?;
            let array = self.alloc_temp(span)?;
            self.emit_ext(ExtOp::NewArray, array as u16, 0, span);
            self.collect_iter_rest(array, &iter, span)?;
            self.bind_element(inner, scope, array, span.point())?;
            self.free_temps(mark);
        }
        self.emit_iter_guard(&iter, handler, span)?;
        if let Some(after) = unpack_after {
            self.bind_label(after);
        }
        Ok(())
    }

    fn emit_iter_open(&mut self, span: Span) -> Result<(u8, usize, usize, usize), JsError> {
        let catch_reg = self.alloc_hidden_local(span)?;
        let try_start = self.new_label();
        let try_end = self.new_label();
        let handler = self.new_label();
        self.bind_label(try_start);
        Ok((catch_reg, try_start, try_end, handler))
    }

    #[optimize(size)]
    fn emit_iter_guard(
        &mut self,
        iter: &IterState,
        handler: (u8, usize, usize, usize),
        span: Span,
    ) -> Result<(), JsError> {
        self.ctx_mut().yield_cleanups.pop();
        let (catch_reg, try_start, try_end, handler_label) = handler;
        self.bind_label(try_end);
        self.push_handler(try_start, try_end, handler_label, catch_reg);
        self.emit_iter_close(iter, span)?;
        let after = self.new_label();
        self.emit_jmp_label(after, span);
        self.bind_label(handler_label);
        self.emit_iter_close_on_throw(iter, catch_reg, span)?;
        self.bind_label(after);
        Ok(())
    }

    fn emit_get_iterator(&mut self, source: u8, span: Span) -> Result<IterState, JsError> {
        let iter = self.alloc_hidden_locals(3, span)?;
        let state = IterState {
            iter,
            next: iter + 1,
            done: iter + 2,
        };
        self.emit_bool(false, state.done, span);
        self.emit_sync_iter_open(source, state.iter, state.next, span)?;
        self.push_yield_cleanup(super::stmt::YieldCleanup::Iterator(state));
        Ok(state)
    }

    #[optimize(size)]
    fn emit_iter_step(&mut self, iter: &IterState, val_reg: u8, span: Span) -> Result<(), JsError> {
        self.emit_undefined(val_reg, span);
        let skip = self.new_label();
        self.emit_jmp_if_true_label(iter.done, skip, span);
        let mark = self.temp_mark();
        let catch_reg = self.alloc_hidden_local(span)?;
        let try_start = self.new_label();
        let try_end = self.new_label();
        let handler = self.new_label();
        let after = self.new_label();
        self.bind_label(try_start);
        self.emit_iter_jump(ExtOp::IterStep, val_reg, iter.iter, after, span);
        let step = self.alloc_temp(span)?;
        self.emit_call_zero(step, iter.next, iter.iter, span)?;
        self.emit_check_object(step, CHECK_STEP_RESULT, span);
        let done_atom = self.atoms.known_or_intern(Atom::DONE, "done");
        let done_val = self.alloc_temp(span)?;
        self.emit_get_prop_atom(done_val, step, done_atom, span)?;
        let not_done = self.new_label();
        let finished = self.new_label();
        self.emit_jmp_if_false_label(done_val, not_done, span);
        self.emit_bool(true, iter.done, span);
        self.emit_jmp_label(finished, span);
        self.bind_label(not_done);
        let value_atom = self.atoms.known_or_intern(Atom::VALUE, "value");
        self.emit_get_prop_atom(val_reg, step, value_atom, span)?;
        self.bind_label(finished);
        self.bind_label(try_end);
        self.push_handler(try_start, try_end, handler, catch_reg);
        self.emit_jmp_label(after, span);
        self.bind_label(handler);
        self.emit_bool(true, iter.done, span);
        self.emit_ext(ExtOp::Throw, catch_reg as u16, 0, span);
        self.bind_label(after);
        self.free_temps(mark);
        self.bind_label(skip);
        Ok(())
    }

    pub(super) fn emit_iter_close(&mut self, iter: &IterState, span: Span) -> Result<(), JsError> {
        let skip = self.new_label();
        self.emit_jmp_if_true_label(iter.done, skip, span);
        self.emit_iter_jump(ExtOp::IterSkipClose, iter.iter, iter.iter, skip, span);
        // A return injected at a yield still lies inside the pattern's exception guard.
        // A throwing close must not make that guard call return a second time.
        self.emit_bool(true, iter.done, span);
        let mark = self.temp_mark();
        let ret = self.alloc_temp(span)?;
        self.emit_iterator_return_call(iter.iter, ret, false, true, span)?;
        self.free_temps(mark);
        self.bind_label(skip);
        Ok(())
    }

    #[optimize(size)]
    fn emit_iter_close_on_throw(
        &mut self,
        iter: &IterState,
        error_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let rethrow = self.new_label();
        self.emit_jmp_if_true_label(iter.done, rethrow, span);
        let try_start = self.new_label();
        let try_end = self.new_label();
        let swallow = self.new_label();
        let dummy = self.alloc_hidden_local(span)?;
        self.bind_label(try_start);
        self.emit_iter_jump(ExtOp::IterSkipClose, iter.iter, iter.iter, rethrow, span);
        let ret = self.alloc_temp(span)?;
        self.emit_iterator_return_call(iter.iter, ret, false, false, span)?;
        self.bind_label(try_end);
        self.push_handler(try_start, try_end, swallow, dummy);
        self.emit_bool(true, iter.done, span);
        self.emit_jmp_label(rethrow, span);
        self.bind_label(swallow);
        self.bind_label(rethrow);
        self.emit_ext(ExtOp::Throw, error_reg as u16, 0, span);
        self.free_temps(mark);
        Ok(())
    }

    #[optimize(size)]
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
        let push_mark = self.temp_mark();
        let win = self.alloc_temps(3, span)?;
        let atom = self.atom_push;
        self.emit_get_prop_atom(win, array, atom, span)?;
        self.emit_mov(win + 1, array, span);
        self.emit_mov(win + 2, val, span);
        self.emit_abc(Opcode::Call, win, 1, 0, span);
        self.free_temps(push_mark);
        self.free_temps(mark);
        self.emit_jmp_label(loop_label, span);
        self.bind_label(done);
        Ok(())
    }

    #[optimize(size)]
    fn bind_object_pattern(
        &mut self,
        props: Range,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        let entries = arena.pat_props(props);
        let first = match entries.first() {
            Some(PatProp::KeyValue { key, .. }) => self.named_key(*key),
            Some(PatProp::Shorthand { name, .. }) => Some(*name),
            _ => None,
        };
        self.emit_require_object_coercible(value_reg, first, span);
        // A nested pattern has no text of its own in the script. See `KnownError::NullPattern`.
        let nested = span.point();
        let mut excluded: Vec<ExcludedKey> = Vec::new();
        for prop in entries {
            let saved_locals = self.ctx().locals_next;
            let saved_wide = self.ctx().wide_locals_next;
            let result = (|| -> Result<(), JsError> {
                match prop {
                    PatProp::KeyValue { key, value } => {
                        let (key, value) = (*key, *value);
                        let key = self.resolve_prop_key(key, span)?;
                        excluded.push(key);
                        let mark = self.temp_mark();
                        let scope = self.element_scope(value, span)?;
                        let out = self.alloc_temp(span)?;
                        self.get_keyed_value(out, value_reg, key, span)?;
                        self.bind_element(value, scope, out, nested)?;
                        self.free_temps(mark);
                    }
                    PatProp::Shorthand { name, init } => {
                        let (name, init) = (*name, *init);
                        let key = ExcludedKey::Atom(name);
                        excluded.push(key);
                        let mark = self.temp_mark();
                        let scope = self.find_target_scope(name, span)?;
                        let out = self.alloc_temp(span)?;
                        self.get_keyed_value(out, value_reg, key, span)?;
                        if !init.is_none() {
                            self.emit_default_if_undefined(init, out, Some(name), span)?;
                        }
                        self.store_in_scope(name, scope, out, span)?;
                        self.free_temps(mark);
                    }
                    PatProp::Rest(rest) => {
                        let rest = *rest;
                        let rest_obj = self.emit_object_rest(value_reg, &excluded, span)?;
                        self.bind_pattern_from_reg(rest, rest_obj, span)?;
                    }
                }
                Ok(())
            })();
            let keep = keep_locals(&excluded, saved_locals);
            self.restore_locals(keep, saved_wide);
            result?;
        }
        Ok(())
    }

    /// Destructuring assignment to an Array/Object expression target.
    #[optimize(size)]
    pub(crate) fn assign_destructure_expr(
        &mut self,
        target: ExprId,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        if self.call_target_throws(target, span)? {
            return Ok(());
        }
        let _guard = crate::nesting::guard()?;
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

    #[optimize(size)]
    fn assign_array_pattern(
        &mut self,
        elems: Range,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        let iter = self.emit_get_iterator(value_reg, span)?;
        let handler = self.emit_iter_open(span)?;
        let saved_locals = self.ctx().locals_next;
        let saved_wide = self.ctx().wide_locals_next;
        for elem in arena.array_elems(elems) {
            let mark = self.temp_mark();
            let val = self.alloc_temp(span)?;
            let ArrayElem::Expr(elem) = elem else {
                self.emit_iter_step(&iter, val, span)?;
                self.free_temps(mark);
                self.restore_locals(saved_locals, saved_wide);
                continue;
            };
            let elem = *elem;
            if let ExprKind::Spread { arg } = self.arena.expr(elem).kind {
                let array = self.alloc_temp(span)?;
                self.emit_ext(ExtOp::NewArray, array as u16, 0, span);
                let lv = self.prepare_optional_lvalue(arg, span)?;
                self.collect_iter_rest(array, &iter, span)?;
                self.store_target_value(arg, lv, array, span)?;
                self.free_temps(mark);
                self.restore_locals(saved_locals, saved_wide);
                break;
            }
            let (target, default_init) = self.destructure_target(elem);
            let inferred = self.identifier_name(target);
            let lv = self.prepare_optional_lvalue(target, span)?;
            self.emit_iter_step(&iter, val, span)?;
            if let Some(init) = default_init {
                self.emit_default_if_undefined(init, val, inferred, span)?;
            }
            self.store_target_value(target, lv, val, span)?;
            self.free_temps(mark);
            self.restore_locals(saved_locals, saved_wide);
        }
        self.emit_iter_guard(&iter, handler, span)
    }

    #[optimize(size)]
    fn assign_object_pattern(
        &mut self,
        props: Range,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        let entries = arena.prop_items(props);
        let first = match entries.first().map(|prop| &arena.props[prop.0 as usize]) {
            Some(PropAst::Init { key, .. }) => self.named_key(*key),
            Some(PropAst::CoverInitialized { name, .. }) => Some(*name),
            _ => None,
        };
        self.emit_require_object_coercible(value_reg, first, span);
        let mut excluded: Vec<ExcludedKey> = Vec::new();
        let saved_locals = self.ctx().locals_next;
        let saved_wide = self.ctx().wide_locals_next;
        for &prop_id in entries {
            let result = self.assign_prop_item(prop_id, value_reg, &mut excluded, span);
            let keep = keep_locals(&excluded, saved_locals);
            self.restore_locals(keep, saved_wide);
            result?;
        }
        Ok(())
    }

    #[optimize(size)]
    fn assign_prop_item(
        &mut self,
        prop_id: PropId,
        value_reg: u8,
        excluded: &mut Vec<ExcludedKey>,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        match &arena.props[prop_id.0 as usize] {
            PropAst::Init { key, value, .. } => {
                let (key, value) = (*key, *value);
                let key = self.resolve_prop_key(key, span)?;
                excluded.push(key);
                let (target, default_init) = self.destructure_target(value);
                let inferred = self.identifier_name(target);
                let mark = self.temp_mark();
                let lv = self.prepare_optional_lvalue(target, span)?;
                let val = self.alloc_temp(span)?;
                self.get_keyed_value(val, value_reg, key, span)?;
                if let Some(init) = default_init {
                    self.emit_default_if_undefined(init, val, inferred, span)?;
                }
                self.store_target_value(target, lv, val, span)?;
                self.free_temps(mark);
                Ok(())
            }
            PropAst::CoverInitialized { name, init } => {
                let (name, init) = (*name, *init);
                let key = ExcludedKey::Atom(name);
                excluded.push(key);
                let mark = self.temp_mark();
                let at = self.arena.expr(init).span.start;
                let lv = self.prepare_name(name, at, span)?;
                let val = self.alloc_temp(span)?;
                self.get_keyed_value(val, value_reg, key, span)?;
                self.emit_default_if_undefined(init, val, Some(name), span)?;
                self.store_lvalue(&lv, val, span)?;
                self.free_temps(mark);
                Ok(())
            }
            PropAst::Spread { arg } => {
                let arg = *arg;
                let mark = self.temp_mark();
                let lv = self.prepare_optional_lvalue(arg, span)?;
                let rest = self.emit_object_rest(value_reg, excluded, span)?;
                self.store_target_value(arg, lv, rest, span)?;
                self.free_temps(mark);
                Ok(())
            }
            PropAst::Method { .. } => Ok(()),
        }
    }

    #[optimize(size)]
    fn assign_target_value(
        &mut self,
        target: ExprId,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let kind = &self.arena.expr(target).kind;
        if matches!(kind, ExprKind::Array { .. } | ExprKind::Object { .. }) {
            return self.assign_destructure_expr(target, value_reg, span.point());
        }
        self.assign_target_from_reg(target, value_reg, span)
    }
}

impl<'a> Compiler<'a> {
    // Direct register writes bypass the checks in prepare_lvalue and store_lvalue.
    // A rejected write must still evaluate the RHS without clobbering the binding.
    #[optimize(size)]
    pub(crate) fn writable_local(&mut self, target: ExprId) -> Result<Option<u8>, JsError> {
        let node = self.arena.expr(target);
        let ExprKind::Identifier(atom) = node.kind else {
            return Ok(None);
        };
        let Resolved::Local {
            reg,
            kind,
            init_pos,
            needs_tdz,
        } = self.resolve_name(atom)?
        else {
            return Ok(None);
        };
        if matches!(kind, BindingKind::Const | BindingKind::FunctionName)
            || (needs_tdz && node.span.start < init_pos)
        {
            return Ok(None);
        }
        Ok(Some(reg))
    }

    #[optimize(size)]
    fn store_checked(
        &mut self,
        atom: Atom,
        at: u32,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let lv = match self.resolve_static(atom)? {
            Resolved::Local {
                reg,
                kind,
                init_pos,
                needs_tdz,
            } => {
                if needs_tdz && kind.has_tdz() && at < init_pos {
                    self.emit_check_tdz(reg, span);
                }
                LValue::Local {
                    reg,
                    immutable: immutable_assign(kind),
                }
            }
            Resolved::WideLocal {
                slot,
                kind,
                init_pos,
                needs_tdz,
            } => {
                self.check_wide_local_tdz(slot, kind, init_pos, needs_tdz, at, span)?;
                LValue::WideLocal {
                    slot,
                    immutable: immutable_assign(kind),
                }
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
                LValue::Upval {
                    index,
                    immutable: immutable_assign(kind),
                }
            }
            Resolved::Global => {
                if self.global_lexical_tdz(atom, at) {
                    self.emit_global_check(atom, span)?;
                }
                let immutable = self
                    .lookup_binding_info(atom)
                    .map_or(ImmutableAssign::Mutable, |binding| {
                        immutable_assign(binding.kind)
                    });
                LValue::Global { atom, immutable }
            }
            Resolved::Dynamic { .. } => {
                return Err(JsError::new(
                    crate::error::ErrorKind::InternalError,
                    "checked store resolved dynamically",
                ));
            }
        };
        self.store_lvalue(&lv, value_reg, span)
    }

    #[optimize(size)]
    fn emit_plain_assign(
        &mut self,
        dst: u8,
        target: ExprId,
        value: ExprId,
        inferred: Option<Atom>,
        span: Span,
    ) -> Result<(), JsError> {
        let name = inferred.filter(|_| self.is_anonymous_function_definition(value));
        if let ExprKind::Identifier(atom) = self.arena.expr(target).kind {
            let at = self.arena.expr(target).span.start;
            let resolved = self.resolve_name(atom)?;
            if let Resolved::Local {
                reg,
                kind,
                init_pos,
                needs_tdz,
            } = resolved
            {
                let unready = needs_tdz && kind.has_tdz() && at < init_pos;
                let immutable = kind == BindingKind::Const || kind == BindingKind::FunctionName;
                if unready || immutable {
                    // In `let x = (x = 1)`, dst is the binding that the check must still see.
                    let mark = self.temp_mark();
                    let tmp = self.alloc_temp(span)?;
                    self.compile_named_initializer(value, tmp, name, span)?;
                    if unready {
                        self.emit_check_tdz(reg, span);
                    }
                    if kind == BindingKind::Const
                        || (kind == BindingKind::FunctionName && self.ctx().strict)
                    {
                        self.emit_throw_known(KnownError::ConstAssign, 0, span);
                    } else if kind == BindingKind::FunctionName {
                        self.emit_mov(dst, tmp, span);
                    } else {
                        self.emit_mov(reg, tmp, span);
                        self.emit_mov(dst, tmp, span);
                    }
                    self.free_temps(mark);
                    return Ok(());
                }
                self.compile_local_store(value, reg, name, span)?;
                self.emit_mov(dst, reg, span);
                return Ok(());
            }
            let mark = self.temp_mark();
            let scope = match resolved {
                Resolved::Dynamic { depth } => {
                    let scope = self.alloc_temp(span)?;
                    self.emit_find_scope(atom, depth, scope, span)?;
                    Some(scope)
                }
                _ => None,
            };
            self.compile_named_initializer(value, dst, name, span)?;
            let result = match scope {
                Some(scope) => self.emit_scope_branch(
                    scope,
                    span,
                    |this| this.emit_scope_set(dst, scope, atom, span),
                    |this| this.store_checked(atom, at, dst, span),
                ),
                None => self.store_checked(atom, at, dst, span),
            };
            self.free_temps(mark);
            return result;
        }
        let mark = self.temp_mark();
        let lv = self.prepare_lvalue(target, span, TargetUse::Store(value))?;
        let result = self.compile_named_initializer(value, dst, name, span);
        if result.is_ok() {
            self.store_lvalue(&lv, dst, span)?;
        }
        self.free_temps(mark);
        result
    }

    #[optimize(size)]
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
        let target_use = TargetUse::Unknown;
        let lv = self.prepare_lvalue(unwrap_paren(self.arena, target), span, target_use)?;
        self.load_lvalue(&lv, dst, span)?;
        match op {
            AssignOp::And => self.emit_jmp_if_false_label(dst, end, span),
            AssignOp::Or => self.emit_jmp_if_true_label(dst, end, span),
            _ => self.emit_ext_nullish_jump(ExtOp::JmpIfNotNullish, dst, end, span),
        }
        self.compile_expr_to(value, dst)?;
        if let Some(atom) = self.identifier_name(target)
            && self.is_anonymous_function_definition(value)
        {
            self.emit_define_function_name(dst, atom, span)?;
        }
        self.store_lvalue(&lv, dst, span)?;
        self.bind_label(end);
        self.free_temps(mark);
        Ok(())
    }

    pub(crate) fn emit_atom_key_const(
        &mut self,
        atom: Atom,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let text = self.atoms.resolve(atom).unwrap_or("");
        if text.is_ascii() {
            let id = self.heap.strings.literal_ascii(text.as_bytes());
            return self.emit_const_value(dst, crate::value::Value::from_string(id), span);
        }
        self.emit_atom_key_const_non_ascii(atom, dst, span)
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn emit_atom_key_const_non_ascii(
        &mut self,
        atom: Atom,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let text = self.atoms.resolve(atom).unwrap_or("");
        let mut units: SmallVec<[u16; 32]> = SmallVec::new();
        units.extend(crate::names::to_units(text));
        self.emit_string_units(dst, &units, span)
    }
}
