// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Iterative lowering for long binary, logical, and member chains.

use alloc::vec::Vec;

use smallvec::SmallVec;

use crate::compiler::bytecode::ExtOp;
use crate::compiler::emit::Compiler;
use crate::compiler::scope::Resolved;
use crate::compiler::spill::OUT_OF_LOCALS;
use crate::error::{ErrorKind, Span};
use crate::parser::PError as JsError;
use crate::parser::ast::*;

use super::{CHAIN_LOOP_THRESHOLD, unwrap_paren};

#[derive(Clone, Copy)]
pub(super) enum ChainLink {
    Conditional,
    Binary,
    Exp,
    Unary,
    Logical,
    Member,
}

impl<'a> Compiler<'a> {
    #[optimize(size)]
    pub(super) fn chain_length(&self, root: ExprId, link: ChainLink) -> usize {
        let mut count = 0;
        let mut cur = root;
        while count <= CHAIN_LOOP_THRESHOLD {
            let next = match (link, &self.arena.expr(cur).kind) {
                (ChainLink::Conditional, ExprKind::Conditional { alternate, .. }) => *alternate,
                (ChainLink::Binary, ExprKind::Binary { left, .. }) => *left,
                (
                    ChainLink::Exp,
                    ExprKind::Binary {
                        op: BinaryOp::Exp,
                        right,
                        ..
                    },
                ) => *right,
                (ChainLink::Unary, ExprKind::Unary { arg, .. }) => *arg,
                (ChainLink::Logical, ExprKind::Logical { left, .. }) => *left,
                (
                    ChainLink::Member,
                    ExprKind::Member {
                        object,
                        optional: false,
                        ..
                    },
                ) if !matches!(self.arena.expr(*object).kind, ExprKind::Super) => *object,
                _ => break,
            };
            count += 1;
            cur = next;
        }
        count
    }

    #[optimize(size)]
    pub(super) fn emit_conditional_chain(&mut self, dst: u8, root: ExprId) -> Result<(), JsError> {
        let mut nodes: Vec<(ExprId, ExprId, Span)> = Vec::new();
        let mut cur = root;
        while let ExprKind::Conditional {
            test,
            consequent,
            alternate,
        } = self.arena.expr(cur).kind
        {
            let node_span = self.arena.expr(cur).span;
            nodes.push((test, consequent, node_span));
            cur = alternate;
        }
        let end_label = self.new_label();
        for (test, consequent, node_span) in nodes {
            let else_label = self.new_label();
            self.emit_branch_false(test, else_label, node_span)?;
            self.compile_expr_to(consequent, dst)?;
            self.emit_jmp_label(end_label, node_span);
            self.bind_label(else_label);
        }
        self.compile_expr_to(cur, dst)?;
        self.bind_label(end_label);
        Ok(())
    }

    #[optimize(size)]
    pub(super) fn try_emit_add_chain(
        &mut self,
        dst: u8,
        root: ExprId,
        span: Span,
    ) -> Result<bool, JsError> {
        let ExprKind::Binary {
            op: BinaryOp::Add,
            left,
            ..
        } = self.arena.expr(root).kind
        else {
            return Ok(false);
        };
        if !matches!(
            self.arena.expr(unwrap_paren(self.arena, left)).kind,
            ExprKind::Binary {
                op: BinaryOp::Add,
                ..
            }
        ) {
            return Ok(false);
        }
        let mut links: SmallVec<[(ExprId, ExprId); 8]> = SmallVec::new();
        let mut cur = root;
        while let ExprKind::Binary {
            op: BinaryOp::Add,
            left,
            right,
        } = self.arena.expr(cur).kind
        {
            links.push((left, right));
            cur = unwrap_paren(self.arena, left);
        }
        links.reverse();
        let mut parts: SmallVec<[ExprId; 8]> = SmallVec::new();
        parts.push(cur);
        for &(_, right) in &links {
            parts.push(right);
        }
        let m = parts.len();
        let Some(first_str) = (0..m).find(|&index| {
            let inner = unwrap_paren(self.arena, parts[index]);
            matches!(self.arena.expr(inner).kind, ExprKind::String(_))
        }) else {
            return Ok(false);
        };
        let items: SmallVec<[ExprId; 8]> = if first_str <= 1 {
            parts
        } else {
            if 1 + (m - first_str) < 3 {
                return Ok(false);
            }
            let mut items: SmallVec<[ExprId; 8]> = SmallVec::new();
            items.push(links[first_str - 1].0);
            items.extend_from_slice(&parts[first_str..]);
            items
        };
        let count = items.len();
        let used = usize::from(self.ctx().locals_next + self.ctx().temp_live);
        if count > 64
            || !self.window_allowed(count)
            || used + count + 32 > usize::from(crate::compiler::emit::MAX_LOCAL_REG)
        {
            return Ok(false);
        }
        let mut last_effect = None;
        for index in (0..count).rev() {
            if !self.unaffected_by_add(items[index])? {
                last_effect = Some(index);
                break;
            }
        }
        let mark = self.temp_mark();
        let start = self.alloc_temps(count as u16, span)?;
        for (index, &item) in items.iter().enumerate() {
            let target = start + index as u8;
            self.compile_expr_to(item, target)?;
            if last_effect.is_some_and(|last| index < last)
                && !is_add_safe_primitive(self.arena, item, 4)
            {
                self.emit_ext(ExtOp::ToAddPrim, u16::from(target), u32::from(target), span);
            }
        }
        let payload = u32::from(start) | (u32::from(count as u8) << 8);
        self.emit_ext(ExtOp::AddJoin, u16::from(dst), payload, span);
        self.free_temps(mark);
        Ok(true)
    }

    fn unaffected_by_add(&mut self, expr: ExprId) -> Result<bool, JsError> {
        let inner = unwrap_paren(self.arena, expr);
        if is_pure_literal(self.arena, inner) {
            return Ok(true);
        }
        match self.arena.expr(inner).kind {
            ExprKind::This => Ok(!self.ctx().checks_uninitialized_this),
            ExprKind::Identifier(atom) => Ok(self.locals_are_private()
                && matches!(
                    self.resolve_name(atom)?,
                    Resolved::Local {
                        needs_tdz: false,
                        ..
                    } | Resolved::WideLocal {
                        needs_tdz: false,
                        ..
                    }
                )),
            _ => Ok(false),
        }
    }

    #[optimize(size)]
    pub(super) fn emit_binary_chain(
        &mut self,
        dst: u8,
        root: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let mut nodes: Vec<(BinaryOp, ExprId, Span)> = Vec::new();
        let mut cur = root;
        while let ExprKind::Binary { op, left, right } = self.arena.expr(cur).kind {
            if op == BinaryOp::In && matches!(self.arena.expr(left).kind, ExprKind::PrivateName(_))
            {
                break;
            }
            let node_span = self.arena.expr(cur).span;
            nodes.push((op, right, node_span));
            cur = left;
        }
        let mark = self.temp_mark();
        let work = if self.is_scratch_reg(dst) {
            dst
        } else {
            self.alloc_temp(span)?
        };
        self.compile_expr_to(cur, work)?;
        for (op, right, node_span) in nodes.into_iter().rev() {
            self.emit_binary_value(work, op, work, right, node_span)?;
        }
        self.emit_mov(dst, work, span);
        self.free_temps(mark);
        Ok(())
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(super) fn emit_exp_chain(&mut self, dst: u8, root: ExprId) -> Result<(), JsError> {
        let mut lefts: Vec<(ExprId, Span)> = Vec::new();
        let mut cur = root;
        loop {
            let node = self.arena.expr(cur);
            let ExprKind::Binary {
                op: BinaryOp::Exp,
                left,
                right,
            } = node.kind
            else {
                break;
            };
            lefts.push((left, node.span));
            cur = right;
        }
        let span = self.arena.expr(root).span;
        let saved_wide = self.ctx().wide_locals_next;
        let mark = self.temp_mark();
        let work = if self.is_scratch_reg(dst) {
            dst
        } else {
            self.alloc_temp(span)?
        };
        let inner_mark = self.temp_mark();
        let result = (|| -> Result<(), JsError> {
            let mut slots: Vec<u16> = Vec::with_capacity(lefts.len());
            for &(left, node_span) in &lefts {
                let slot = self.alloc_wide_temp()?;
                slots.push(slot);
                let reg = self.alloc_temp(node_span)?;
                self.compile_expr_to(left, reg)?;
                self.emit_set_wide_local(reg, slot, node_span);
                self.free_temps(inner_mark);
            }
            self.compile_expr_to(cur, work)?;
            for (&slot, &(_, node_span)) in slots.iter().zip(lefts.iter()).rev() {
                let left_reg = self.alloc_temp(node_span)?;
                self.emit_get_wide_local(left_reg, slot, node_span);
                self.emit_binary_regs(work, BinaryOp::Exp, left_reg, work, node_span);
                self.free_temps(inner_mark);
            }
            Ok(())
        })();
        if result.is_ok() && work != dst {
            self.emit_mov(dst, work, span);
        }
        self.ctx_mut().wide_locals_next = saved_wide;
        self.free_temps(mark);
        result
    }

    fn alloc_wide_temp(&mut self) -> Result<u16, JsError> {
        let slot = self.ctx().wide_locals_next;
        if slot == u16::MAX {
            return Err(JsError::new(ErrorKind::InternalError, OUT_OF_LOCALS));
        }
        let f = self.ctx_mut();
        f.wide_locals_next = slot + 1;
        f.max_regs = f.max_regs.max(slot + 1);
        Ok(slot)
    }

    #[optimize(size)]
    pub(super) fn emit_logical_chain(
        &mut self,
        dst: u8,
        root: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let mut nodes: Vec<(LogicalOp, ExprId, Span)> = Vec::new();
        let mut cur = root;
        while let ExprKind::Logical { op, left, right } = self.arena.expr(cur).kind {
            let node_span = self.arena.expr(cur).span;
            nodes.push((op, right, node_span));
            cur = left;
        }
        let mark = self.temp_mark();
        let work = if self.is_scratch_reg(dst) {
            dst
        } else {
            self.alloc_temp(span)?
        };
        self.compile_expr_to(cur, work)?;
        let labels: Vec<usize> = nodes.iter().map(|_| self.new_label()).collect();
        for (index, (op, right, node_span)) in nodes.into_iter().enumerate().rev() {
            self.emit_logical_jump(op, work, labels[index], node_span);
            let child_mark = self.temp_mark();
            self.compile_expr_to(right, work)?;
            self.free_temps(child_mark);
            self.bind_label(labels[index]);
        }
        self.emit_mov(dst, work, span);
        self.free_temps(mark);
        Ok(())
    }

    #[optimize(size)]
    pub(super) fn emit_member_chain(
        &mut self,
        dst: u8,
        root: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let mut props: Vec<(MemberProp, Span)> = Vec::new();
        let mut cur = root;
        while let ExprKind::Member {
            object,
            property,
            optional: false,
        } = self.arena.expr(cur).kind
        {
            if matches!(self.arena.expr(object).kind, ExprKind::Super)
                || self.is_arguments_length(cur)
                || self.is_indexed_arguments(cur)
                || self.virtual_rest_length(cur).is_some()
                || self.is_indexed_rest(cur)
            {
                break;
            }
            let node_span = self.arena.expr(cur).span;
            props.push((property, node_span));
            cur = object;
        }
        let mark = self.temp_mark();
        let work = if self.is_scratch_reg(dst) {
            dst
        } else {
            self.alloc_temp(span)?
        };
        self.compile_expr_to(cur, work)?;
        for (property, node_span) in props.into_iter().rev() {
            self.emit_member_on_reg(work, work, property, node_span)?;
        }
        self.emit_mov(dst, work, span);
        self.free_temps(mark);
        Ok(())
    }
}

fn is_pure_literal(arena: &AstArena, expr: ExprId) -> bool {
    matches!(
        arena.expr(unwrap_paren(arena, expr)).kind,
        ExprKind::Number(_)
            | ExprKind::String(_)
            | ExprKind::Boolean(_)
            | ExprKind::Null
            | ExprKind::BigInt(_)
    )
}

fn is_add_safe_primitive(arena: &AstArena, expr: ExprId, depth: u32) -> bool {
    match &arena.expr(unwrap_paren(arena, expr)).kind {
        ExprKind::Number(_)
        | ExprKind::BigInt(_)
        | ExprKind::String(_)
        | ExprKind::Boolean(_)
        | ExprKind::Null
        | ExprKind::Template { .. }
        | ExprKind::Unary { .. }
        | ExprKind::Update { .. }
        | ExprKind::Binary { .. } => true,
        ExprKind::Conditional {
            consequent,
            alternate,
            ..
        } if depth > 0 => {
            is_add_safe_primitive(arena, *consequent, depth - 1)
                && is_add_safe_primitive(arena, *alternate, depth - 1)
        }
        _ => false,
    }
}
