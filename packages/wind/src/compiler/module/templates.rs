// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Template literal and tagged-template lowering.

use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::expr::unwrap_paren;
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::*;
use crate::value::Value;

impl<'a> Compiler<'a> {
    #[optimize(size)]
    pub(crate) fn emit_template_ast(
        &mut self,
        dst: u8,
        parts: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let count = parts.len;
        if count == 0 {
            return self.emit_string_units(dst, &[], span);
        }
        let used = usize::from(self.ctx().locals_next + self.ctx().temp_live);
        if !self.window_allowed(count as usize)
            || used + count as usize + 32 > usize::from(crate::compiler::emit::MAX_LOCAL_REG)
        {
            return self.emit_template(dst, parts, span);
        }
        let (arena, strings) = (self.arena, self.strings);
        let mark = self.temp_mark();
        let start = self.alloc_temps(count as u16, span)?;
        let items = arena.template_parts(parts);
        let last_effect = self.last_template_effect(items)?;
        for (index, part) in items.iter().enumerate() {
            let target = start + index as u8;
            match part {
                TemplatePart::Quasi(quasi) => {
                    let id = quasi.cooked.unwrap_or(quasi.raw);
                    self.emit_string_units(target, strings.units(id), span)?;
                }
                TemplatePart::Expr(expr) => {
                    self.compile_expr_to(*expr, target)?;
                    if last_effect.is_some_and(|last| index < last) && !self.is_primitive(*expr) {
                        self.emit_template_primitive(target, span);
                    }
                }
            }
        }
        let payload = u32::from(start) | (u32::from(count as u8) << 8);
        self.emit_ext(ExtOp::TemplateConcat, u16::from(dst), payload, span);
        self.free_temps(mark);
        Ok(())
    }

    #[optimize(size)]
    pub(crate) fn emit_template(
        &mut self,
        dst: u8,
        parts: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let items = self.arena.template_parts(parts);
        if items.is_empty() {
            self.emit_string_units(dst, &[], span)?;
            return Ok(());
        }
        let mut first = true;
        for part in items {
            match part {
                TemplatePart::Quasi(quasi) => {
                    let id = quasi.cooked.unwrap_or(quasi.raw);
                    let units = self.strings.units(id);
                    if first {
                        self.emit_string_units(dst, units, span)?;
                        first = false;
                    } else {
                        let mark = self.temp_mark();
                        let rhs = self.alloc_temp(span)?;
                        self.emit_string_units(rhs, units, span)?;
                        self.emit_abc(Opcode::Add, dst, dst, rhs, span);
                        self.free_temps(mark);
                    }
                }
                TemplatePart::Expr(expr) => {
                    let mark = self.temp_mark();
                    let rhs = self.alloc_temp(span)?;
                    self.compile_expr_to(*expr, rhs)?;
                    if !self.is_primitive(*expr) {
                        self.emit_template_primitive(rhs, span);
                    }
                    if first {
                        self.emit_undefined(dst, span);
                        first = false;
                    }
                    self.emit_abc(Opcode::Add, dst, dst, rhs, span);
                    self.free_temps(mark);
                }
            }
        }
        Ok(())
    }

    /// Converts an object as a string conversion would, before any other code can change it.
    /// An addition would prefer `valueOf`, which gives a date library's objects their number.
    #[optimize(size)]
    pub(crate) fn emit_template_primitive(&mut self, reg: u8, span: Span) {
        self.emit_ext(
            ExtOp::ToPropertyKey,
            u16::from(reg),
            u32::from(reg) | (1 << 8),
            span,
        );
    }

    /// The last part that can run page code, so every object before it is converted early.
    /// Joining all parts at once is faster, and right as long as the later ones only read.
    #[optimize(size)]
    pub(crate) fn last_template_effect(
        &mut self,
        parts: &[TemplatePart],
    ) -> Result<Option<usize>, JsError> {
        for (index, part) in parts.iter().enumerate().rev() {
            if let TemplatePart::Expr(expr) = part
                && !self.only_reads(*expr)?
            {
                return Ok(Some(index));
            }
        }
        Ok(None)
    }

    #[optimize(size)]
    pub(crate) fn is_primitive(&self, expr: ExprId) -> bool {
        matches!(
            self.arena.expr(unwrap_paren(self.arena, expr)).kind,
            ExprKind::Number(_)
                | ExprKind::BigInt(_)
                | ExprKind::String(_)
                | ExprKind::Boolean(_)
                | ExprKind::Null
                | ExprKind::Template { .. }
                | ExprKind::Unary { .. }
                | ExprKind::Update { .. }
                | ExprKind::Binary { .. }
        )
    }

    /// Whether `expr` runs no page code and cannot throw before its value is converted.
    #[optimize(size)]
    fn only_reads(&mut self, expr: ExprId) -> Result<bool, JsError> {
        let inner = unwrap_paren(self.arena, expr);
        let unary = match &self.arena.expr(inner).kind {
            ExprKind::Unary { op, arg } => Some((*op, *arg)),
            _ => None,
        };
        if let Some((op, arg)) = unary {
            return match op {
                UnaryOp::Typeof => self.template_unaffected(arg),
                UnaryOp::Not => self.only_reads(arg),
                _ => Ok(false),
            };
        }
        self.template_unaffected(inner)
    }

    fn template_unaffected(&mut self, expr: ExprId) -> Result<bool, JsError> {
        let inner = unwrap_paren(self.arena, expr);
        Ok(match self.arena.expr(inner).kind {
            ExprKind::Identifier(atom) => {
                self.locals_are_private()
                    && matches!(
                        self.resolve_name(atom)?,
                        crate::compiler::scope::Resolved::Local {
                            needs_tdz: false,
                            ..
                        } | crate::compiler::scope::Resolved::WideLocal {
                            needs_tdz: false,
                            ..
                        }
                    )
            }
            ExprKind::This => !self.ctx().checks_uninitialized_this,
            ExprKind::Number(_)
            | ExprKind::String(_)
            | ExprKind::Boolean(_)
            | ExprKind::Null
            | ExprKind::BigInt(_)
            | ExprKind::RegExp { .. }
            | ExprKind::Function(_)
            | ExprKind::Arrow(_) => true,
            _ => false,
        })
    }

    #[optimize(size)]
    pub(crate) fn emit_tagged_template(
        &mut self,
        dst: u8,
        tag: ExprId,
        parts: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let quasi_ids: Vec<(Option<StrId>, StrId)> = self
            .arena
            .template_parts(parts)
            .iter()
            .filter_map(|p| match p {
                TemplatePart::Quasi(q) => Some((q.cooked, q.raw)),
                _ => None,
            })
            .collect();
        let exprs: Vec<ExprId> = self
            .arena
            .template_parts(parts)
            .iter()
            .filter_map(|p| match p {
                TemplatePart::Expr(e) => Some(*e),
                _ => None,
            })
            .collect();
        let argc = 1 + exprs.len();
        if !self.temps_fit(2 + argc as u16) {
            return self.emit_large_tagged_template(dst, tag, &quasi_ids, &exprs, span);
        }
        let mark = self.temp_mark();
        let base = self.alloc_temps(2 + argc as u16, span)?;
        let result = self.emit_tagged_inner(base, dst, tag, &quasi_ids, &exprs, span);
        self.free_temps(mark);
        result
    }

    #[optimize(size)]
    fn emit_large_tagged_template(
        &mut self,
        dst: u8,
        tag: ExprId,
        quasi_ids: &[(Option<StrId>, StrId)],
        exprs: &[ExprId],
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let base = self.alloc_temps(2, span)?;
        self.emit_tag_callee(tag, base, span)?;
        let tpl = self.alloc_temp(span)?;
        self.emit_template_from_cache(tpl, quasi_ids, span)?;
        let holder_mark = self.temp_mark();
        let holder = self.alloc_temp(span)?;
        let start = self.ctx().locals_next + self.ctx().temp_live;
        self.emit_ext(ExtOp::NewArray, u16::from(holder), u32::from(start), span);
        let index = self.alloc_temp(span)?;
        self.emit_number(index, 0.0, span)?;
        self.emit_abc(Opcode::SetElem, holder, index, tpl, span);
        self.emit_abci(Opcode::AddIntImm, index, index, 1, span);
        for &expr in exprs {
            let elem_mark = self.temp_mark();
            let value = self.alloc_temp(span)?;
            self.compile_expr_to(expr, value)?;
            self.emit_abc(Opcode::SetElem, holder, index, value, span);
            self.emit_abci(Opcode::AddIntImm, index, index, 1, span);
            self.free_temps(elem_mark);
        }
        self.free_temps(holder_mark);
        let payload = u32::from(holder) | (1u32 << 8) | (1u32 << 16);
        let tag_span = self.arena.expr(tag).span;
        self.emit_ext(ExtOp::CallSpread, base as u16, payload, tag_span);
        if base != dst {
            self.emit_mov(dst, base, span);
        }
        self.free_temps(mark);
        Ok(())
    }

    #[optimize(size)]
    fn emit_template_from_cache(
        &mut self,
        dst: u8,
        quasi_ids: &[(Option<StrId>, StrId)],
        span: Span,
    ) -> Result<(), JsError> {
        let overflow = || {
            JsError::new(
                crate::error::ErrorKind::InternalError,
                "constant pool overflow",
            )
        };
        let count = u16::try_from(quasi_ids.len()).map_err(|_| overflow())?;
        let first = self.ctx().consts.len();
        if first + 1 + 2 * usize::from(count) > 0xFF_FFFF {
            return Err(overflow());
        }
        self.ctx_mut().consts.push(Value::UNDEFINED);
        for &(cooked, raw) in quasi_ids {
            let cooked_value = match cooked {
                Some(id) => self.string_const_value(self.strings.units(id)),
                None => Value::UNDEFINED,
            };
            let raw_value = self.string_const_value(self.strings.units(raw));
            self.ctx_mut().consts.push(cooked_value);
            self.ctx_mut().consts.push(raw_value);
        }
        let payload = ((first as u32) & 0xFFFF) | (u32::from(count) << 16);
        let arg0 = u16::from(dst) | (((first >> 16) as u16) << 8);
        self.emit_ext(ExtOp::GetTemplate, arg0, payload, span);
        Ok(())
    }

    #[optimize(size)]
    fn emit_tag_callee(&mut self, tag: ExprId, base: u8, span: Span) -> Result<(), JsError> {
        let node = self.arena.expr(tag);
        if self.is_parenthesized_member(tag) {
            return self.emit_parenthesized_callee(tag, base, span);
        }
        if let ExprKind::Member {
            object,
            property,
            optional: false,
        } = node.kind
        {
            if matches!(self.arena.expr(object).kind, ExprKind::Super) {
                return self.emit_super_callee(base, property, span);
            }
            self.compile_expr_to(object, base + 1)?;
            match property {
                MemberProp::Ident(atom) => {
                    if let Some(slot) = self.reusable_ic_slot(atom) {
                        self.emit_abc(Opcode::GetPropIc, base, base + 1, slot, node.span);
                    } else {
                        let inner = self.temp_mark();
                        let key = self.alloc_temp(node.span)?;
                        self.emit_atom_key_const(atom, key, node.span)?;
                        self.emit_abc(Opcode::GetElem, base, base + 1, key, node.span);
                        self.free_temps(inner);
                    }
                }
                MemberProp::Expr(key_expr) => {
                    let inner = self.temp_mark();
                    let key = self.alloc_temp(node.span)?;
                    self.compile_expr_to(key_expr, key)?;
                    self.emit_abc(Opcode::GetElem, base, base + 1, key, node.span);
                    self.free_temps(inner);
                }
                MemberProp::Private(atom) => {
                    self.emit_private_get(base, base + 1, atom, node.span)?
                }
            }
        } else {
            self.emit_callee(tag, base, span)?;
        }
        Ok(())
    }

    #[optimize(size)]
    fn emit_tagged_inner(
        &mut self,
        base: u8,
        dst: u8,
        tag: ExprId,
        quasi_ids: &[(Option<StrId>, StrId)],
        exprs: &[ExprId],
        span: Span,
    ) -> Result<(), JsError> {
        let argc = 1 + exprs.len();
        self.emit_tag_callee(tag, base, span)?;
        self.emit_template_from_cache(base + 2, quasi_ids, span)?;
        for (i, expr) in exprs.iter().enumerate() {
            self.compile_expr_to(*expr, base + 3 + i as u8)?;
        }
        let tag_span = self.arena.expr(tag).span;
        self.emit_abc(Opcode::Call, base, argc as u8, 0, tag_span);
        self.emit_mov(dst, base, span);
        Ok(())
    }
}
