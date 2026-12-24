// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct emission for names that resolve through dynamic `with` scopes.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::expr::unwrap_paren;
use crate::compiler::scope::{BindingKind, Resolved};
use crate::error::{ErrorKind, Span};
use crate::parser::PError as JsError;
use crate::parser::ast::*;
use crate::value::Value;
use crate::vm::eval_scope::{EVAL_SCOPE_PREFIX, EvalKind};

/// One active dynamic `with` scope in a function frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DynamicScope {
    pub reg: u8,
    pub frame: usize,
}

#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(crate) struct EvalState {
    pub in_params: bool,
    pub eval_vars: Vec<Atom>,
    pub eval_script: Option<bool>,
}

pub(crate) fn dynamic_error() -> JsError {
    JsError::new(
        ErrorKind::InternalError,
        "dynamic binding resolved statically",
    )
}

fn eval_kind(kind: BindingKind) -> EvalKind {
    match kind {
        BindingKind::Var => EvalKind::Var,
        BindingKind::Let => EvalKind::Let,
        BindingKind::Const => EvalKind::Const,
        BindingKind::FunctionName => EvalKind::FunctionName,
        BindingKind::Class => EvalKind::Class,
        BindingKind::Function => EvalKind::Function,
        BindingKind::Param => EvalKind::Param,
        BindingKind::Catch => EvalKind::Catch,
        BindingKind::Arguments => EvalKind::Arguments,
    }
}

impl<'a> Compiler<'a> {
    pub(crate) fn has_dynamic_scopes(&self) -> bool {
        let mut cursor = Some(self.cur);
        while let Some(index) = cursor {
            let Some(ctx) = self.funcs.get(index) else {
                break;
            };
            if !ctx.dynamic_scopes.is_empty() {
                return true;
            }
            cursor = ctx.parent;
        }
        false
    }

    pub(crate) fn dynamic_shadows(&self, atom: Atom) -> bool {
        self.has_dynamic_scopes() && self.dynamic_depth(atom) > 0
    }

    pub(crate) fn dynamic_depth(&self, atom: Atom) -> u8 {
        let mut depth = 0usize;
        let mut cursor = Some(self.cur);
        while let Some(index) = cursor {
            let Some(ctx) = self.funcs.get(index) else {
                break;
            };
            if let Some((_, frame_idx)) = self.lookup_binding(index, atom) {
                let own = ctx
                    .dynamic_scopes
                    .iter()
                    .filter(|s| s.frame > frame_idx)
                    .count();
                return depth.saturating_add(own).min(255) as u8;
            }
            depth += ctx.dynamic_scopes.len();
            if depth >= usize::from(u8::MAX) {
                return u8::MAX;
            }
            cursor = ctx.parent;
        }
        depth.min(255) as u8
    }

    /// The register or closure slot that holds the innermost dynamic scope, if code here is in one.
    pub(crate) fn scope_source(&self) -> Option<u8> {
        if let Some(scope) = self.ctx().dynamic_scopes.last() {
            return Some(scope.reg);
        }
        let mut parent = self.ctx().parent;
        while let Some(index) = parent {
            let Some(ctx) = self.funcs.get(index) else {
                break;
            };
            if !ctx.dynamic_scopes.is_empty() {
                return Some(SCOPE_FROM_CLOSURE);
            }
            parent = ctx.parent;
        }
        None
    }

    pub(crate) fn emit_find_scope(
        &mut self,
        atom: Atom,
        depth: u8,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let source = self.scope_source().unwrap_or(SCOPE_FROM_CLOSURE);
        let idx = self.chunk_atom_idx(atom)?;
        let header = u16::from(dst) | (u16::from(source) << 8);
        let payload = u32::from(idx) | (u32::from(depth) << 16);
        self.emit_ext(ExtOp::FindScope, header, payload, span);
        Ok(())
    }

    pub(crate) fn emit_scope_branch(
        &mut self,
        scope: u8,
        span: Span,
        found: impl FnOnce(&mut Self) -> Result<(), JsError>,
        missing: impl FnOnce(&mut Self) -> Result<(), JsError>,
    ) -> Result<(), JsError> {
        let missing_label = self.new_label();
        let end_label = self.new_label();
        self.emit_ext_nullish_jump(ExtOp::JmpIfNullish, scope, missing_label, span);
        found(self)?;
        self.emit_jmp_label(end_label, span);
        self.bind_label(missing_label);
        missing(self)?;
        self.bind_label(end_label);
        Ok(())
    }

    pub(crate) fn emit_find_scope_branch(
        &mut self,
        atom: Atom,
        depth: u8,
        scope: u8,
        span: Span,
        found: impl FnOnce(&mut Self) -> Result<(), JsError>,
        missing: impl FnOnce(&mut Self) -> Result<(), JsError>,
    ) -> Result<(), JsError> {
        let find_pc = self.ctx().code.len();
        self.emit_find_scope(atom, depth, scope, span)?;
        let end_label = self.new_label();
        let found_start = self.ctx().code.len();
        found(self)?;
        self.emit_jmp_label(end_label, span);
        let skip = self.ctx().code.len() - found_start;
        debug_assert!(skip > 0 && skip <= u8::MAX as usize);
        self.ctx_mut().code[find_pc + 1] |= (skip as u32) << 24;
        missing(self)?;
        self.bind_label(end_label);
        Ok(())
    }

    pub(crate) fn emit_scope_get(
        &mut self,
        dst: u8,
        object: u8,
        atom: Atom,
        span: Span,
    ) -> Result<(), JsError> {
        let idx = self.chunk_atom_idx(atom)?;
        let header = u16::from(dst) | (u16::from(object) << 8);
        self.emit_ext(ExtOp::ScopeGet, header, u32::from(idx), span);
        Ok(())
    }

    pub(crate) fn emit_scope_set(
        &mut self,
        value: u8,
        object: u8,
        atom: Atom,
        span: Span,
    ) -> Result<(), JsError> {
        let idx = self.chunk_atom_idx(atom)?;
        let header = u16::from(value) | (u16::from(object) << 8);
        self.emit_ext(ExtOp::ScopeSet, header, u32::from(idx), span);
        Ok(())
    }

    pub(crate) fn emit_scope_this(&mut self, reg: u8, span: Span) {
        self.emit_ext(ExtOp::ScopeThis, u16::from(reg), 0, span);
    }

    pub(crate) fn emit_scope_delete(
        &mut self,
        dst: u8,
        object: u8,
        atom: Atom,
        span: Span,
    ) -> Result<(), JsError> {
        let idx = self.chunk_atom_idx(atom)?;
        let header = u16::from(dst) | (u16::from(object) << 8);
        self.emit_ext(ExtOp::ScopeDelete, header, u32::from(idx), span);
        Ok(())
    }

    pub(crate) fn emit_new_closure(&mut self, dst: u8, child_idx: u16, span: Span) {
        let source = self.scope_source().unwrap_or(0);
        let payload = u32::from(child_idx) | (u32::from(source) << 16);
        self.emit_ext(ExtOp::NewClosure, u16::from(dst), payload, span);
    }

    pub(crate) fn emit_dynamic_read(
        &mut self,
        atom: Atom,
        depth: u8,
        dst: u8,
        at: u32,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let scope = self.alloc_temp(span)?;
        let result = self.emit_find_scope_branch(
            atom,
            depth,
            scope,
            span,
            |this| this.emit_scope_get(dst, scope, atom, span),
            |this| this.emit_static_identifier(atom, at, span, dst),
        );
        self.free_temps(mark);
        result
    }

    pub(crate) fn emit_dynamic_typeof(
        &mut self,
        atom: Atom,
        depth: u8,
        dst: u8,
        span: Span,
        arg_span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let scope = self.alloc_temp(span)?;
        let result = self.emit_find_scope_branch(
            atom,
            depth,
            scope,
            span,
            |this| {
                this.emit_scope_get(dst, scope, atom, span)?;
                this.emit_ext(ExtOp::TypeOf, u16::from(dst), u32::from(dst), span);
                Ok(())
            },
            |this| this.emit_static_typeof(atom, arg_span.start, arg_span, dst),
        );
        self.free_temps(mark);
        result
    }

    pub(crate) fn emit_static_typeof(
        &mut self,
        atom: Atom,
        at: u32,
        span: Span,
        dst: u8,
    ) -> Result<(), JsError> {
        if matches!(self.resolve_static(atom)?, Resolved::Global) {
            let atom_idx = self.chunk_atom_idx(atom)?;
            self.emit_ext(ExtOp::TypeOfGlobal, dst as u16, atom_idx as u32, span);
            return Ok(());
        }
        self.emit_static_identifier(atom, at, span, dst)?;
        self.emit_ext(ExtOp::TypeOf, dst as u16, u32::from(dst), span);
        Ok(())
    }

    /// Whether `expr` is a name that only a `with` or `eval` scope can resolve at run time.
    pub(crate) fn is_dynamic_name(&mut self, expr: ExprId) -> Result<bool, JsError> {
        let ExprKind::Identifier(atom) = self.arena.expr(expr).kind else {
            return Ok(false);
        };
        Ok(matches!(self.resolve_name(atom)?, Resolved::Dynamic { .. }))
    }

    pub(crate) fn emit_callee(
        &mut self,
        callee: ExprId,
        base: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let inner = unwrap_paren(self.arena, callee);
        let node = self.arena.expr(inner);
        if let ExprKind::Identifier(atom) = node.kind {
            let atom_span = node.span;
            if let Resolved::Dynamic { depth } = self.resolve_name(atom)? {
                let mark = self.temp_mark();
                let result = self.emit_find_scope_branch(
                    atom,
                    depth,
                    base + 1,
                    atom_span,
                    |this| {
                        this.emit_scope_get(base, base + 1, atom, atom_span)?;
                        this.emit_scope_this(base + 1, atom_span);
                        Ok(())
                    },
                    |this| this.emit_static_identifier(atom, atom_span.start, atom_span, base),
                );
                self.free_temps(mark);
                return result;
            }
        }
        self.compile_expr_to(callee, base)?;
        self.emit_undefined(base + 1, span);
        Ok(())
    }

    pub(crate) fn emit_delete_name(
        &mut self,
        atom: Atom,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        match self.resolve_name(atom)? {
            Resolved::Dynamic { depth } => {
                let mark = self.temp_mark();
                let scope = self.alloc_temp(span)?;
                let result = self.emit_find_scope_branch(
                    atom,
                    depth,
                    scope,
                    span,
                    |this| this.emit_scope_delete(dst, scope, atom, span),
                    |this| this.emit_static_delete_name(atom, dst, span),
                );
                self.free_temps(mark);
                result
            }
            _ => self.emit_static_delete_name(atom, dst, span),
        }
    }

    fn emit_static_delete_name(&mut self, atom: Atom, dst: u8, span: Span) -> Result<(), JsError> {
        if !matches!(self.resolve_static(atom)?, Resolved::Global) {
            self.emit_bool(false, dst, span);
            return Ok(());
        }
        let idx = self.chunk_atom_idx(atom)?;
        self.emit_ext(ExtOp::GlobalDelete, dst as u16, u32::from(idx), span);
        Ok(())
    }

    pub(crate) fn store_name(
        &mut self,
        atom: Atom,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        if let Resolved::Dynamic { depth } = self.resolve_name(atom)? {
            let mark = self.temp_mark();
            let scope = self.alloc_temp(span)?;
            let result = self.emit_find_scope_branch(
                atom,
                depth,
                scope,
                span,
                |this| this.emit_scope_set(value_reg, scope, atom, span),
                |this| this.store_static_name(atom, value_reg, span),
            );
            self.free_temps(mark);
            return result;
        }
        self.store_static_name(atom, value_reg, span)
    }

    /// Loads the scope that holds `atom` now, because evaluating a value for it can delete or
    /// add the name. `None` means that the compiler already knows the binding.
    pub(crate) fn find_target_scope(
        &mut self,
        atom: Atom,
        span: Span,
    ) -> Result<Option<u8>, JsError> {
        let Resolved::Dynamic { depth } = self.resolve_name(atom)? else {
            return Ok(None);
        };
        let scope = self.alloc_temp(span)?;
        self.emit_find_scope(atom, depth, scope, span)?;
        Ok(Some(scope))
    }

    pub(crate) fn store_in_scope(
        &mut self,
        atom: Atom,
        scope: Option<u8>,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let Some(scope) = scope else {
            return self.store_static_name(atom, value_reg, span);
        };
        self.emit_scope_branch(
            scope,
            span,
            |this| this.emit_scope_set(value_reg, scope, atom, span),
            |this| this.store_static_name(atom, value_reg, span),
        )
    }

    pub(crate) fn emit_variable_scope(
        &mut self,
        atom: Atom,
        dst: u8,
        declare: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let source = self.scope_source().unwrap_or(SCOPE_FROM_CLOSURE);
        let idx = self.chunk_atom_idx(atom)?;
        let header = u16::from(dst) | (u16::from(source) << 8);
        let payload = u32::from(idx) | (u32::from(declare) << 16);
        self.emit_ext(ExtOp::VariableScope, header, payload, span);
        Ok(())
    }

    pub(crate) fn find_own_binding(
        &self,
        atom: Atom,
    ) -> Option<(usize, crate::compiler::scope::Binding)> {
        let cur = self.cur;
        let mut cursor = Some(cur);
        while let Some(index) = cursor {
            let ctx = self.funcs.get(index)?;
            if index == cur {
                if let Some(binding) = ctx
                    .scopes
                    .get(ctx.func_scope)
                    .and_then(|frame| frame.find(atom))
                {
                    return Some((index, binding));
                }
            } else {
                for frame in ctx.scopes.iter().rev() {
                    if frame.own_vars
                        && let Some(binding) = frame.find(atom)
                    {
                        return Some((index, binding));
                    }
                }
            }
            cursor = ctx.parent;
        }
        None
    }

    pub(crate) fn record_eval_scope(&mut self, in_params: bool) -> Result<u16, JsError> {
        struct Entry {
            name: String,
            binding: crate::compiler::scope::Binding,
            fi: usize,
            depth: u8,
            own: bool,
            var_like: bool,
            hides_no_var: bool,
        }
        let cur = self.cur;
        let ctx = &self.funcs[cur];
        let script = ctx.parent.is_none() || ctx.eval.eval_script == Some(true);
        let eval_code = ctx.eval.eval_script.is_some();
        let caller_parent = ctx.parent;
        let mut entries: Vec<Entry> = Vec::new();
        let mut seen: Vec<Atom> = Vec::new();
        let mut base_depth = 0usize;
        let mut func = Some(cur);
        while let Some(fi) = func {
            let Some(ctx) = self.funcs.get(fi) else {
                break;
            };
            let root = ctx.scopes.len() == 1;
            for (frame_idx, frame) in ctx.scopes.iter().enumerate().rev() {
                let own_depth = ctx
                    .dynamic_scopes
                    .iter()
                    .filter(|scope| scope.frame > frame_idx)
                    .count();
                let depth = base_depth.saturating_add(own_depth).min(255) as u8;
                let own = fi == cur || (eval_code && Some(fi) == caller_parent && frame.own_vars);
                for binding in &frame.bindings {
                    if binding.global {
                        continue;
                    }
                    let Some(name) = self.atoms.resolve(binding.atom) else {
                        continue;
                    };
                    if name.starts_with('\0') || seen.contains(&binding.atom) {
                        continue;
                    }
                    seen.push(binding.atom);
                    let var_like = match binding.kind {
                        BindingKind::Var | BindingKind::Param | BindingKind::Arguments => true,
                        BindingKind::Function => {
                            frame_idx == ctx.func_scope || (root && frame_idx == 0)
                        }
                        BindingKind::Catch => frame.simple_catch,
                        _ => false,
                    };
                    let hides_no_var = binding.kind == BindingKind::Catch
                        && !ctx.scopes[..frame_idx]
                            .iter()
                            .any(|outer| outer.find(binding.atom).is_some());
                    entries.push(Entry {
                        name: name.to_owned(),
                        binding: *binding,
                        fi,
                        depth,
                        own,
                        var_like,
                        hides_no_var,
                    });
                }
            }
            base_depth += ctx.dynamic_scopes.len();
            func = ctx.parent;
        }
        let mut seen_private: Vec<Atom> = Vec::new();
        for frame in self.private_scopes.iter().rev() {
            for &(raw, hidden) in frame {
                if seen_private.contains(&raw) {
                    continue;
                }
                seen_private.push(raw);
                let mut base = 0usize;
                let mut cursor = Some(cur);
                while let Some(fi) = cursor {
                    let Some(ctx) = self.funcs.get(fi) else {
                        break;
                    };
                    if let Some((binding, frame_idx)) = self.lookup_binding(fi, hidden) {
                        let own_depth = ctx
                            .dynamic_scopes
                            .iter()
                            .filter(|scope| scope.frame > frame_idx)
                            .count();
                        let depth = base.saturating_add(own_depth).min(255) as u8;
                        let own = fi == cur
                            || (eval_code
                                && Some(fi) == caller_parent
                                && ctx.scopes[frame_idx].own_vars);
                        let raw_name = self.atoms.resolve(raw).unwrap_or_default();
                        entries.push(Entry {
                            name: format!("\0#{raw_name}"),
                            binding,
                            fi,
                            depth,
                            own,
                            var_like: true,
                            hides_no_var: false,
                        });
                        break;
                    }
                    base += ctx.dynamic_scopes.len();
                    cursor = ctx.parent;
                }
            }
        }
        entries.sort_by_key(|entry| (entry.depth, entry.own));
        let total = base_depth.min(255) as u8;
        let mut text = format!(
            "{EVAL_SCOPE_PREFIX}{}{}|{}|",
            u8::from(script),
            u8::from(in_params),
            total
        );
        let mut first = true;
        for entry in entries {
            let slot = entry
                .binding
                .wide_slot
                .unwrap_or(u16::from(entry.binding.reg));
            let (upvalue, encoded_slot) = if entry.fi == cur {
                self.mark_captured(entry.binding.owner, entry.binding.id);
                (false, slot)
            } else {
                let index =
                    self.ensure_upvalue(cur, entry.binding.owner, entry.binding.id, slot)?;
                (true, index)
            };
            let tdz = entry.binding.needs_tdz && entry.binding.kind.has_tdz();
            let flags = u32::from(eval_kind(entry.binding.kind).code())
                | (u32::from(upvalue) << 4)
                | (u32::from(tdz) << 5)
                | (u32::from(entry.own) << 6)
                | (u32::from(entry.var_like) << 7)
                | (u32::from(entry.depth) << 8)
                | (u32::from(entry.hides_no_var) << 16);
            if !first {
                text.push(';');
            }
            first = false;
            text.push_str(&format!("{}={encoded_slot}={flags}", entry.name));
        }
        let value = Value::from_string(self.heap.strings.intern_str(&text));
        let index = self.intern_const(value)?;
        u16::try_from(index)
            .map_err(|_| JsError::new(ErrorKind::InternalError, "constant pool overflow"))
    }

    pub(crate) fn store_static_name(
        &mut self,
        atom: Atom,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        match self.resolve_static(atom)? {
            Resolved::Local { reg, .. } => self.emit_mov(reg, value_reg, span),
            Resolved::WideLocal { slot, .. } => self.emit_set_wide_local(value_reg, slot, span),
            Resolved::Upval { index, .. } => {
                self.emit_abx(Opcode::SetUpval, value_reg, index, span);
            }
            Resolved::Global => {
                let idx = self.chunk_atom_idx(atom)?;
                self.emit_ext(ExtOp::SetGlobalIc, value_reg as u16, u32::from(idx), span);
            }
            Resolved::Dynamic { .. } => return Err(dynamic_error()),
        }
        Ok(())
    }
}
