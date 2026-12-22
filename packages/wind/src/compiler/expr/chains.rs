// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Iterative lowering for long binary, logical, and member chains.

use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::*;

use super::{CHAIN_LOOP_THRESHOLD, binary_const_op};

impl<'a> Compiler<'a> {
    pub(super) fn binary_chain_length(&self, root: ExprId) -> usize {
        let mut count = 0;
        let mut cur = root;
        while count <= CHAIN_LOOP_THRESHOLD {
            let ExprKind::Binary { left, .. } = self.arena.expr(cur).kind else {
                break;
            };
            count += 1;
            cur = left;
        }
        count
    }

    pub(super) fn logical_chain_length(&self, root: ExprId) -> usize {
        let mut count = 0;
        let mut cur = root;
        while count <= CHAIN_LOOP_THRESHOLD {
            let ExprKind::Logical { left, .. } = self.arena.expr(cur).kind else {
                break;
            };
            count += 1;
            cur = left;
        }
        count
    }

    pub(super) fn member_chain_length(&self, root: ExprId) -> usize {
        let mut count = 0;
        let mut cur = root;
        while count <= CHAIN_LOOP_THRESHOLD {
            let ExprKind::Member {
                object,
                optional: false,
                ..
            } = self.arena.expr(cur).kind
            else {
                break;
            };
            if matches!(self.arena.expr(object).kind, ExprKind::Super) {
                break;
            }
            count += 1;
            cur = object;
        }
        count
    }

    pub(super) fn emit_binary_chain(
        &mut self,
        dst: u8,
        root: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let mut nodes: Vec<(BinaryOp, ExprId, Span)> = Vec::new();
        let mut cur = root;
        loop {
            let ExprKind::Binary { op, left, right } = self.arena.expr(cur).kind else {
                break;
            };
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
            let child_mark = self.temp_mark();
            if let Some(imm) = self.add_imm(op, right) {
                self.emit_abci(Opcode::AddIntImm, work, work, imm, node_span);
                self.free_temps(child_mark);
                continue;
            }
            if let Some(spec) = binary_const_op(op)
                && let Some(value) = self.const_expr_value(right)
            {
                self.emit_binary_const(work, spec, work, value, false, node_span)?;
                self.free_temps(child_mark);
                continue;
            }
            let r = self.operand_reg(right)?.0;
            self.emit_binary_regs(work, op, work, r, node_span);
            self.free_temps(child_mark);
        }
        if work != dst {
            self.emit_mov(dst, work, span);
        }
        self.free_temps(mark);
        Ok(())
    }

    pub(super) fn emit_logical_chain(
        &mut self,
        dst: u8,
        root: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let mut nodes: Vec<(LogicalOp, ExprId, Span)> = Vec::new();
        let mut cur = root;
        loop {
            let ExprKind::Logical { op, left, right } = self.arena.expr(cur).kind else {
                break;
            };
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
            match op {
                LogicalOp::And => self.emit_jmp_if_false_label(work, labels[index], node_span),
                LogicalOp::Or => self.emit_jmp_if_true_label(work, labels[index], node_span),
                LogicalOp::Nullish => self.emit_ext_nullish_jump(
                    ExtOp::JmpIfNotNullish,
                    work,
                    labels[index],
                    node_span,
                ),
            }
            let child_mark = self.temp_mark();
            self.compile_expr_to(right, work)?;
            self.free_temps(child_mark);
            self.bind_label(labels[index]);
        }
        if work != dst {
            self.emit_mov(dst, work, span);
        }
        self.free_temps(mark);
        Ok(())
    }

    pub(super) fn emit_member_chain(
        &mut self,
        dst: u8,
        root: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let mut props: Vec<(MemberProp, Span)> = Vec::new();
        let mut cur = root;
        loop {
            let ExprKind::Member {
                object,
                property,
                optional: false,
            } = self.arena.expr(cur).kind
            else {
                break;
            };
            if matches!(self.arena.expr(object).kind, ExprKind::Super) {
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
        if work != dst {
            self.emit_mov(dst, work, span);
        }
        self.free_temps(mark);
        Ok(())
    }
}
