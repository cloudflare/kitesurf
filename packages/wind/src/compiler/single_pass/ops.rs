// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Constant values, operator mapping, folding, and arrow lookahead helpers.

use crate::compiler::bytecode::{BINARY_CONST_LEFT, BinaryConstOp, Opcode};
use crate::value::Value;

use super::lexer::P;

/// Compile-time constant value for folding and immediate operands.
#[derive(Clone, Debug)]
pub(crate) enum CV {
    Num(f64),
    Bool(bool),
    Null,
    Undef,
    Str(Box<[u16]>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Op {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Exp,
    Shl,
    Shr,
    Ushr,
    BitAnd,
    BitOr,
    BitXor,
    Eq,
    Neq,
    StrictEq,
    StrictNeq,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Nullish,
}

pub(super) fn op_from_token(p: P) -> Option<(u8, Op)> {
    Some(match p {
        P::OrOr => (2, Op::Or),
        P::AndAnd => (3, Op::And),
        P::QuestionQuestion => (1, Op::Nullish),
        P::BitOr => (4, Op::BitOr),
        P::BitXor => (5, Op::BitXor),
        P::BitAnd => (6, Op::BitAnd),
        P::EqEq => (7, Op::Eq),
        P::Neq => (7, Op::Neq),
        P::EqEqEq => (7, Op::StrictEq),
        P::NeqEq => (7, Op::StrictNeq),
        P::Lt => (8, Op::Lt),
        P::Le => (8, Op::Le),
        P::Gt => (8, Op::Gt),
        P::Ge => (8, Op::Ge),
        P::Shl => (9, Op::Shl),
        P::Shr => (9, Op::Shr),
        P::Ushr => (9, Op::Ushr),
        P::Plus => (10, Op::Add),
        P::Minus => (10, Op::Sub),
        P::Star => (11, Op::Mul),
        P::Slash => (11, Op::Div),
        P::Percent => (11, Op::Mod),
        P::StarStar => (12, Op::Exp),
        _ => return None,
    })
}

pub(super) fn compound_op(p: P) -> Option<Op> {
    Some(match p {
        P::PlusAssign => Op::Add,
        P::MinusAssign => Op::Sub,
        P::StarAssign => Op::Mul,
        P::SlashAssign => Op::Div,
        P::PercentAssign => Op::Mod,
        P::StarStarAssign => Op::Exp,
        P::ShlAssign => Op::Shl,
        P::ShrAssign => Op::Shr,
        P::UshrAssign => Op::Ushr,
        P::BitAndAssign => Op::BitAnd,
        P::BitOrAssign => Op::BitOr,
        P::BitXorAssign => Op::BitXor,
        _ => return None,
    })
}

pub(super) fn is_assign_token(p: P) -> bool {
    matches!(
        p,
        P::Assign
            | P::PlusAssign
            | P::MinusAssign
            | P::StarAssign
            | P::SlashAssign
            | P::PercentAssign
            | P::StarStarAssign
            | P::ShlAssign
            | P::ShrAssign
            | P::UshrAssign
            | P::BitAndAssign
            | P::BitOrAssign
            | P::BitXorAssign
            | P::AndAndAssign
            | P::OrOrAssign
            | P::NullishAssign
    )
}

pub(super) fn binary_const_op(op: Op) -> Option<BinaryConstOp> {
    Some(match op {
        Op::Add => BinaryConstOp::Add,
        Op::Sub => BinaryConstOp::Sub,
        Op::Mul => BinaryConstOp::Mul,
        Op::Div => BinaryConstOp::Div,
        Op::Mod => BinaryConstOp::Mod,
        Op::Shl => BinaryConstOp::Shl,
        Op::Shr => BinaryConstOp::Shr,
        Op::Ushr => BinaryConstOp::Ushr,
        Op::BitAnd => BinaryConstOp::BitAnd,
        Op::BitOr => BinaryConstOp::BitOr,
        Op::BitXor => BinaryConstOp::BitXor,
        Op::StrictEq => BinaryConstOp::StrictEq,
        Op::Lt => BinaryConstOp::Lt,
        Op::Le => BinaryConstOp::Le,
        _ => return None,
    })
}

pub(super) fn imm_opcode(spec: BinaryConstOp) -> Option<Opcode> {
    Some(match spec {
        BinaryConstOp::Mul => Opcode::MulImm,
        BinaryConstOp::Shl => Opcode::ShlImm,
        BinaryConstOp::Shr => Opcode::ShrImm,
        BinaryConstOp::Ushr => Opcode::UshrImm,
        BinaryConstOp::BitAnd => Opcode::BitAndImm,
        BinaryConstOp::BitOr => Opcode::BitOrImm,
        BinaryConstOp::BitXor => Opcode::BitXorImm,
        _ => return None,
    })
}

pub(super) fn cv_value(cv: &CV) -> Option<Value> {
    Some(match cv {
        CV::Num(n) => Value::from_number(*n),
        CV::Bool(b) => {
            if *b {
                Value::TRUE
            } else {
                Value::FALSE
            }
        }
        CV::Null => Value::NULL,
        CV::Undef => Value::UNDEFINED,
        CV::Str(_) => return None,
    })
}

fn cv_number(cv: &CV) -> Option<f64> {
    match cv {
        CV::Num(n) => Some(*n),
        CV::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        CV::Null => Some(0.0),
        CV::Undef => Some(f64::NAN),
        CV::Str(_) => None,
    }
}

fn to_int32(number: f64) -> i32 {
    if !number.is_finite() || number == 0.0 {
        return 0;
    }
    let wrapped = number.trunc().rem_euclid(4_294_967_296.0);
    wrapped as u32 as i32
}

fn truthy(cv: &CV) -> bool {
    match cv {
        CV::Num(n) => *n != 0.0 && !n.is_nan(),
        CV::Bool(b) => *b,
        CV::Null | CV::Undef => false,
        CV::Str(units) => !units.is_empty(),
    }
}

pub(super) fn cv_str(text: &str) -> CV {
    let out: Vec<u16> = text.encode_utf16().collect();
    CV::Str(out.into_boxed_slice())
}

pub(super) fn fold_unary(p: P, cv: &CV) -> Option<CV> {
    Some(match p {
        P::Not => CV::Bool(!truthy(cv)),
        P::Minus => CV::Num(-cv_number(cv)?),
        P::Plus => CV::Num(cv_number(cv)?),
        P::Tilde => CV::Num(!to_int32(cv_number(cv)?) as f64),
        _ => return None,
    })
}

pub(super) fn fold_binary(op: Op, left: &CV, right: &CV) -> Option<CV> {
    if let (CV::Str(a), CV::Str(b)) = (left, right) {
        return Some(match op {
            Op::Add => {
                let mut out = Vec::with_capacity(a.len() + b.len());
                out.extend_from_slice(a);
                out.extend_from_slice(b);
                CV::Str(out.into_boxed_slice())
            }
            Op::StrictEq => CV::Bool(a == b),
            Op::StrictNeq => CV::Bool(a != b),
            Op::Lt => CV::Bool(a < b),
            Op::Le => CV::Bool(a <= b),
            Op::Gt => CV::Bool(a > b),
            Op::Ge => CV::Bool(a >= b),
            _ => return None,
        });
    }
    let (a, b) = (cv_number(left)?, cv_number(right)?);
    Some(match op {
        Op::Add => CV::Num(a + b),
        Op::Sub => CV::Num(a - b),
        Op::Mul => CV::Num(a * b),
        Op::Div => CV::Num(a / b),
        Op::Mod => CV::Num(a % b),
        Op::Exp => CV::Num(a.powf(b)),
        Op::Shl => CV::Num(to_int32(a).wrapping_shl(to_int32(b) as u32 & 31) as f64),
        Op::Shr => CV::Num(to_int32(a).wrapping_shr(to_int32(b) as u32 & 31) as f64),
        Op::Ushr => CV::Num(((to_int32(a) as u32) >> (to_int32(b) as u32 & 31)) as i32 as f64),
        Op::BitAnd => CV::Num((to_int32(a) & to_int32(b)) as f64),
        Op::BitOr => CV::Num((to_int32(a) | to_int32(b)) as f64),
        Op::BitXor => CV::Num((to_int32(a) ^ to_int32(b)) as f64),
        Op::StrictEq | Op::Eq => CV::Bool(a == b),
        Op::StrictNeq | Op::Neq => CV::Bool(a != b),
        Op::Lt => CV::Bool(a < b),
        Op::Le => CV::Bool(a <= b),
        Op::Gt => CV::Bool(a > b),
        Op::Ge => CV::Bool(a >= b),
        _ => return None,
    })
}

pub(super) fn folded_i8(cv: &CV) -> Option<i8> {
    let CV::Num(n) = cv else {
        return None;
    };
    if n.fract() != 0.0 || *n < i8::MIN as f64 || *n > i8::MAX as f64 {
        return None;
    }
    Some(*n as i8)
}

pub(super) fn binary_const_sub(spec: BinaryConstOp, const_left: bool) -> u8 {
    spec as u8 | if const_left { BINARY_CONST_LEFT } else { 0 }
}

pub(super) fn paren_arrow_possible(bytes: &[u8], open: usize) -> bool {
    let skip_ws = |mut i: usize| -> usize {
        while let Some(&c) = bytes.get(i) {
            match c {
                b' ' | b'\t' | 0x0B | 0x0C | b'\n' | b'\r' => i += 1,
                _ => break,
            }
        }
        i
    };
    let mut i = skip_ws(open + 1);
    loop {
        let Some(&b) = bytes.get(i) else {
            return false;
        };
        if b == b')' {
            i += 1;
            break;
        }
        if !(b.is_ascii_alphabetic() || b == b'_' || b == b'$') {
            return false;
        }
        i += 1;
        while bytes
            .get(i)
            .is_some_and(|&c| c.is_ascii_alphanumeric() || c == b'_' || c == b'$')
        {
            i += 1;
        }
        i = skip_ws(i);
        match bytes.get(i) {
            Some(b',') => {
                i = skip_ws(i + 1);
            }
            Some(b')') => {
                i += 1;
                break;
            }
            _ => return false,
        }
    }
    i = skip_ws(i);
    bytes.get(i) == Some(&b'=') && bytes.get(i + 1) == Some(&b'>')
}
