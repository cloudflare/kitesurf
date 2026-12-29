// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared expression operand and operator helpers.

use alloc::boxed::Box;

use crate::atom::Atom;
use crate::compiler::bytecode::{ElemIndex, ExtOp, Opcode};
use crate::compiler::emit::Compiler;
use crate::error::Span;
use crate::parser::ast::*;

pub(super) fn fused_jump_op(op: BinaryOp, flipped: bool) -> Option<Opcode> {
    if flipped {
        return None;
    }
    Some(match op {
        BinaryOp::Lt => Opcode::LtJmpFalse,
        BinaryOp::Le => Opcode::LeJmpFalse,
        BinaryOp::StrictEq => Opcode::EqJmpFalse,
        _ => return None,
    })
}

pub(crate) fn unwrap_paren(arena: &AstArena, mut expr: ExprId) -> ExprId {
    while let ExprKind::Paren { inner } = arena.expr(expr).kind {
        expr = inner;
    }
    expr
}

/// The callee of a large call that needs an argument array.
pub(crate) enum LargeCall {
    Plain(ExprId),
    Method { object: ExprId, atom: Atom },
    Computed { object: ExprId, key: ExprId },
    Private { object: ExprId, raw: Atom },
    Super(MemberProp),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImmutableAssign {
    Mutable,
    Const,
    FunctionName,
}

#[rustfmt::skip]
pub(crate) enum LValue {
    Local { reg: u8, immutable: ImmutableAssign },
    WideLocal { slot: u16, immutable: ImmutableAssign },
    Upval { index: u16, immutable: ImmutableAssign },
    Global { atom: Atom, immutable: ImmutableAssign },
    Dynamic { scope: u8, atom: Atom, fallback: Box<LValue> },
    Prop { obj: u8, ic: Option<u8>, atom: Atom },
    Elem { obj: u8, key: u8 },
    ElemAt { obj: u8, key: u8, index: ElemIndex },
    Private { obj: u8, atom: Atom },
    Super { recv: u8, base: u8, key: u8 },
}

/// The logical operator an assignment token stands for, when it is one.
pub(crate) fn logical_assign(op: AssignOp) -> Option<LogicalOp> {
    Some(match op {
        AssignOp::And => LogicalOp::And,
        AssignOp::Or => LogicalOp::Or,
        AssignOp::Nullish => LogicalOp::Nullish,
        _ => return None,
    })
}

impl Compiler<'_> {
    /// Jumps to `label` when `reg` decides the value of `reg op right`.
    pub(crate) fn emit_logical_jump(&mut self, op: LogicalOp, reg: u8, label: usize, span: Span) {
        match op {
            LogicalOp::And => self.emit_jmp_if_false_label(reg, label, span),
            LogicalOp::Or => self.emit_jmp_if_true_label(reg, label, span),
            LogicalOp::Nullish => {
                self.emit_ext_nullish_jump(ExtOp::JmpIfNotNullish, reg, label, span);
            }
        }
    }
}

pub(crate) fn compound_binary(op: AssignOp) -> Option<BinaryOp> {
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
