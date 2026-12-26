// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Streaming bytecode-to-IR seam for optimizing backends.

use smallvec::SmallVec;

use crate::branchless::branchless_lower_bound;
use crate::compiler::bytecode::{
    ChunkBody, ExtOp, Opcode, RETURN_ITER_RESULT, TYPEOF_SWITCH_TABLE, decode_a, decode_b,
    decode_bx, decode_c, decode_op,
};
use crate::compiler::{instruction_words, jump_target};

#[rustfmt::skip]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct IrBlock { pub id: u32, pub start_pc: u32, pub is_loop_header: bool }

#[rustfmt::skip]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IrBinOp {
    Add, Sub, Mul, Div, Mod, Pow, BitAnd, BitOr, BitXor, Shl, Shr, Ushr,
    StrictEq, Eq, NotEq, StrictNotEq, Lt, Le, Gt, Ge, In, InstanceOf,
}

#[rustfmt::skip]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IrUnaryOp { Neg, Not, BitNot, Pos, TypeOf }

#[rustfmt::skip]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IrOp {
    LoadConst { dst: u8, idx: u32 },
    Move { dst: u8, src: u8 },
    BinOp { op: IrBinOp, dst: u8, lhs: u8, rhs: u8 },
    UnaryOp { op: IrUnaryOp, dst: u8, src: u8 },
    GetPropIc { dst: u8, obj: u8, ic: u8 },
    SetPropIc { obj: u8, val: u8, ic: u8 },
    GetElem { dst: u8, obj: u8, key: u8 },
    SetElem { obj: u8, key: u8, val: u8 },
    GetGlobal { dst: u8, slot: u32 },
    SetGlobal { slot: u32, val: u8 },
    /// Window base `base` holds callee at `base`, receiver at `base + 1`.
    Call { dst: u8, callee: u8, base: u8, argc: u8 },
    Jump { target_pc: u32 },
    Branch { cond: u8, target_pc: u32, jump_if_true: bool },
    Return { src: u8 },
    Throw { src: u8 },
    /// Lossless raw fallback; `words[1]` is zero for one-word instructions.
    Opaque { op: Opcode, pc: u32, words: [u32; 2] },
}

/// Receives blocks and instructions in program order.
pub trait IrSink {
    fn on_block(&mut self, block: IrBlock);
    fn on_op(&mut self, pc: u32, op: IrOp);
}

/// Streams the IR of `body` without building a graph.
pub fn emit_ir(body: &ChunkBody, sink: &mut impl IrSink) {
    let code = &body.code;
    let mut starts: SmallVec<[u32; 16]> = SmallVec::new();
    let mut headers: SmallVec<[u32; 8]> = SmallVec::new();
    starts.push(0);
    let mut pc = 0usize;
    while pc < code.len() {
        let word = code[pc];
        let op = decode_op(word);
        if let Some(target) = jump_target(code, pc, word)
            && let Ok(target) = u32::try_from(target)
            && (target as usize) < code.len()
        {
            starts.push(target);
            if target as usize <= pc {
                headers.push(target);
            }
            if op == Opcode::StepLtJmp {
                let slow = target.saturating_sub(1);
                starts.push(slow);
                if slow as usize <= pc {
                    headers.push(slow);
                }
            }
        }
        if op == Opcode::Switch {
            let slots = usize::from(decode_bx(word)) + 1;
            let extra = usize::from(code.get(pc + 1).copied().unwrap_or(0) != TYPEOF_SWITCH_TABLE);
            let end = (pc + 2 + slots + extra).min(code.len());
            for entry in pc + 2..end {
                starts.push(entry as u32);
            }
        }
        pc += instruction_words(word).max(1);
    }
    for handler in body.handlers() {
        starts.push(handler.handler_pc);
    }
    starts.sort_unstable();
    starts.dedup();
    headers.sort_unstable();
    headers.dedup();
    let mut block_id = 0u32;
    let mut next_start = 0usize;
    let mut pc = 0usize;
    while pc < code.len() {
        if next_start < starts.len() && starts[next_start] as usize == pc {
            let start_pc = pc as u32;
            let index = branchless_lower_bound(&headers, start_pc, |&h| h);
            sink.on_block(IrBlock {
                id: block_id,
                start_pc,
                is_loop_header: headers.get(index) == Some(&start_pc),
            });
            block_id += 1;
            next_start += 1;
        }
        let word = code[pc];
        let width = instruction_words(word).max(1);
        let second = if width > 1 {
            code.get(pc + 1).copied().unwrap_or(0)
        } else {
            0
        };
        sink.on_op(pc as u32, lower(code, pc, word, second));
        pc += width;
    }
}

fn binary(op: IrBinOp, dst: u8, lhs: u8, rhs: u8) -> IrOp {
    IrOp::BinOp { op, dst, lhs, rhs }
}

fn unary(op: IrUnaryOp, dst: u8, src: u8) -> IrOp {
    IrOp::UnaryOp { op, dst, src }
}

fn opaque(op: Opcode, pc: usize, word: u32, second: u32) -> IrOp {
    IrOp::Opaque {
        op,
        pc: pc as u32,
        words: [word, second],
    }
}

fn jump_pc(code: &[u32], pc: usize, word: u32) -> Option<u32> {
    jump_target(code, pc, word).and_then(|target| u32::try_from(target).ok())
}

fn lower(code: &[u32], pc: usize, word: u32, second: u32) -> IrOp {
    let a = decode_a(word);
    let b = decode_b(word);
    let c = decode_c(word);
    let op = decode_op(word);
    match op {
        Opcode::Mov => match u8::try_from(decode_bx(word)) {
            Ok(src) => IrOp::Move { dst: a, src },
            Err(_) => opaque(op, pc, word, second),
        },
        Opcode::LoadConst => IrOp::LoadConst {
            dst: a,
            idx: u32::from(decode_bx(word)),
        },
        Opcode::Add => binary(IrBinOp::Add, a, b, c),
        Opcode::Sub => binary(IrBinOp::Sub, a, b, c),
        Opcode::Mul => binary(IrBinOp::Mul, a, b, c),
        Opcode::Div => binary(IrBinOp::Div, a, b, c),
        Opcode::Mod => binary(IrBinOp::Mod, a, b, c),
        Opcode::BitAnd => binary(IrBinOp::BitAnd, a, b, c),
        Opcode::BitOr => binary(IrBinOp::BitOr, a, b, c),
        Opcode::BitXor => binary(IrBinOp::BitXor, a, b, c),
        Opcode::Shl => binary(IrBinOp::Shl, a, b, c),
        Opcode::Shr => binary(IrBinOp::Shr, a, b, c),
        Opcode::Ushr => binary(IrBinOp::Ushr, a, b, c),
        Opcode::StrictEq => binary(IrBinOp::StrictEq, a, b, c),
        Opcode::Lt => binary(IrBinOp::Lt, a, b, c),
        Opcode::Le => binary(IrBinOp::Le, a, b, c),
        Opcode::Neg => match u8::try_from(decode_bx(word)) {
            Ok(src) => unary(IrUnaryOp::Neg, a, src),
            Err(_) => opaque(op, pc, word, second),
        },
        Opcode::Not => match u8::try_from(decode_bx(word)) {
            Ok(src) => unary(IrUnaryOp::Not, a, src),
            Err(_) => opaque(op, pc, word, second),
        },
        Opcode::GetPropIc => IrOp::GetPropIc {
            dst: a,
            obj: b,
            ic: c,
        },
        Opcode::SetPropIc => IrOp::SetPropIc {
            obj: a,
            val: b,
            ic: c,
        },
        Opcode::GetElem => IrOp::GetElem {
            dst: a,
            obj: b,
            key: c,
        },
        Opcode::SetElem => IrOp::SetElem {
            obj: a,
            key: b,
            val: c,
        },
        Opcode::GetGlobalIc | Opcode::GetGlobalSlot => IrOp::GetGlobal {
            dst: a,
            slot: u32::from(decode_bx(word)),
        },
        Opcode::SetGlobalSlot => IrOp::SetGlobal {
            slot: u32::from(decode_bx(word)),
            val: a,
        },
        Opcode::Call => IrOp::Call {
            dst: a,
            callee: a,
            base: a,
            argc: b,
        },
        Opcode::Jmp => match jump_pc(code, pc, word) {
            Some(target_pc) => IrOp::Jump { target_pc },
            None => opaque(op, pc, word, second),
        },
        Opcode::JmpIfFalse | Opcode::JmpIfTrue => match jump_pc(code, pc, word) {
            Some(target_pc) => IrOp::Branch {
                cond: a,
                target_pc,
                jump_if_true: op == Opcode::JmpIfTrue,
            },
            None => opaque(op, pc, word, second),
        },
        Opcode::Return if c != RETURN_ITER_RESULT => IrOp::Return { src: a },
        Opcode::Ext => lower_ext(pc, word, second),
        _ => opaque(op, pc, word, second),
    }
}

fn lower_ext(pc: usize, word: u32, second: u32) -> IrOp {
    let opcode = decode_op(word);
    let Some(op) = ExtOp::from_byte(decode_a(word)) else {
        return opaque(opcode, pc, word, second);
    };
    let dst = match u8::try_from(decode_bx(word)) {
        Ok(dst) => dst,
        Err(_) => return opaque(opcode, pc, word, second),
    };
    let b0 = second as u8;
    let b1 = (second >> 8) as u8;
    match op {
        ExtOp::Pow => binary(IrBinOp::Pow, dst, b0, b1),
        ExtOp::Eq => binary(IrBinOp::Eq, dst, b0, b1),
        ExtOp::NotEq => binary(IrBinOp::NotEq, dst, b0, b1),
        ExtOp::StrictNotEq => binary(IrBinOp::StrictNotEq, dst, b0, b1),
        ExtOp::Gt => binary(IrBinOp::Gt, dst, b0, b1),
        ExtOp::Ge => binary(IrBinOp::Ge, dst, b0, b1),
        ExtOp::In => binary(IrBinOp::In, dst, b0, b1),
        ExtOp::InstanceOf => binary(IrBinOp::InstanceOf, dst, b0, b1),
        ExtOp::BitNot => unary(IrUnaryOp::BitNot, dst, b0),
        ExtOp::TypeOf => unary(IrUnaryOp::TypeOf, dst, b0),
        ExtOp::Throw => IrOp::Throw { src: dst },
        ExtOp::SetGlobalIc => IrOp::SetGlobal {
            slot: second & 0xFFFF,
            val: dst,
        },
        ExtOp::LoadConstWide => IrOp::LoadConst { dst, idx: second },
        _ => opaque(opcode, pc, word, second),
    }
}

/// Materialized structure-of-arrays IR function.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct IrFunction {
    pub blocks: Vec<IrBlock>,
    pub pcs: Vec<u32>,
    pub ops: Vec<IrOp>,
}

impl IrFunction {
    pub fn from_chunk(body: &ChunkBody) -> Self {
        let mut function = Self::default();
        emit_ir(body, &mut function);
        function
    }
}

impl IrSink for IrFunction {
    fn on_block(&mut self, block: IrBlock) {
        self.blocks.push(block);
    }

    fn on_op(&mut self, pc: u32, op: IrOp) {
        self.pcs.push(pc);
        self.ops.push(op);
    }
}

#[cfg(test)]
#[path = "ir_tests.rs"]
mod tests;
