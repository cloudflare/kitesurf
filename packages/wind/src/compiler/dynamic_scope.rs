// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct emission for names that resolve through dynamic `with` scopes.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::expr::unwrap_paren;
use crate::compiler::scope::Resolved;
use crate::error::{ErrorKind, Span};
use crate::parser::PError as JsError;
use crate::parser::ast::*;

/// One active dynamic `with` scope in a function frame.
#[derive(Clone, Copy)]
pub(crate) struct DynamicScope {
    pub reg: u8,
    pub frame: usize,
}

pub(crate) fn dynamic_error() -> JsError {
    JsError::new(
        ErrorKind::InternalError,
        "dynamic binding resolved statically",
    )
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
        self.emit_find_scope(atom, depth, scope, span)?;
        let result = self.emit_scope_branch(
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
        self.emit_find_scope(atom, depth, scope, span)?;
        let result = self.emit_scope_branch(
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

    pub(crate) fn emit_chain_callee(
        &mut self,
        callee: ExprId,
        inner: ExprId,
        base: u8,
        fail: usize,
        span: Span,
    ) -> Result<(), JsError> {
        let dynamic = match self.arena.expr(inner).kind {
            ExprKind::Identifier(atom) => {
                matches!(self.resolve_name(atom)?, Resolved::Dynamic { .. })
            }
            _ => false,
        };
        if dynamic {
            return self.emit_callee(inner, base, span);
        }
        self.emit_chain_node(callee, base, fail)?;
        self.emit_undefined(base + 1, span);
        Ok(())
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
                self.emit_find_scope(atom, depth, base + 1, atom_span)?;
                let result = self.emit_scope_branch(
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
                self.emit_find_scope(atom, depth, scope, span)?;
                let result = self.emit_scope_branch(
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
        match self.resolve_name(atom)? {
            Resolved::Dynamic { depth } => {
                let mark = self.temp_mark();
                let scope = self.alloc_temp(span)?;
                self.emit_find_scope(atom, depth, scope, span)?;
                let result = self.emit_scope_branch(
                    scope,
                    span,
                    |this| this.emit_scope_set(value_reg, scope, atom, span),
                    |this| this.store_static_name(atom, value_reg, span),
                );
                self.free_temps(mark);
                result
            }
            _ => self.store_static_name(atom, value_reg, span),
        }
    }

    fn store_static_name(&mut self, atom: Atom, value_reg: u8, span: Span) -> Result<(), JsError> {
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
