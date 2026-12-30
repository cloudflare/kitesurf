// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Decodes the straight-line JS leaf shapes that run without a call frame.
//! Each plan is packed into one word so execution never loops over bytecode.

use super::decode::jump_target;
use super::{
    BINARY_CONST_LEFT, BinaryConstOp, ChunkBody, ChunkFlags, CompareTest, ExtOp, JUMP_WHEN_TRUE,
    Opcode, PrimKind, RETURN_UNDEFINED, decode_a, decode_b, decode_bx, decode_c, decode_imm8,
    decode_op,
};
use crate::value::Value;

pub(crate) const LEAF_THIS_PROP_PROP: u8 = 1;
pub(crate) const LEAF_THIS_PROP_ELEM_ARG: u8 = 2;
pub(crate) const LEAF_SET_THIS_PROP: u8 = 3;
pub(crate) const LEAF_BIT_ASSIGN_THIS_GLOBAL: u8 = 4;
pub(crate) const LEAF_BIT_TEST_OR_EQ_THIS_GLOBAL: u8 = 5;
pub(crate) const LEAF_CMP_THIS_GLOBAL_PROP: u8 = 6;
pub(crate) const LEAF_SELECT_THIS_GLOBAL_PROP: u8 = 7;
pub(crate) const LEAF_CMP_ARG_PROPS: u8 = 8;
pub(crate) const LEAF_INC_THIS_PROP: u8 = 9;
pub(crate) const LEAF_ARG_EQ_CONSTS: u8 = 10;
pub(crate) const LEAF_ARG_IN_RANGES: u8 = 11;
pub(crate) const LEAF_TYPEOF_ARG: u8 = 12;

const fn pack_plan(kind: u8, b1: u8, b2: u8, b3: u8, b4: u8, b5: u8, b6: u8) -> u64 {
    (kind as u64)
        | ((b1 as u64) << 8)
        | ((b2 as u64) << 16)
        | ((b3 as u64) << 24)
        | ((b4 as u64) << 32)
        | ((b5 as u64) << 40)
        | ((b6 as u64) << 48)
}

#[inline(always)]
fn is_global_get(word: u32) -> bool {
    matches!(decode_op(word), Opcode::GetGlobalIc | Opcode::GetGlobalSlot)
}

#[inline(always)]
fn param_reg(body: &ChunkBody, reg: u8) -> bool {
    reg >= 1 && u16::from(reg) <= body.param_count
}

fn returns_reg(code: &[u32], pc: usize, reg: u8) -> bool {
    code.get(pc).is_some_and(|&word| {
        decode_op(word) == Opcode::Return && decode_bx(word) == 0 && decode_a(word) == reg
    })
}

fn returns_undefined(code: &[u32], pc: usize) -> bool {
    code.get(pc).is_some_and(|&word| {
        decode_op(word) == Opcode::Return && decode_bx(word) == RETURN_UNDEFINED
    })
}

fn const_i32(body: &ChunkBody, index: u32) -> Option<i32> {
    body.consts
        .get(index as usize)
        .and_then(|value| value.as_i32())
}

fn decode_this_prop_prop(body: &ChunkBody) -> Option<u64> {
    let code = &body.code[..];
    if code.len() != 3 {
        return None;
    }
    let (w0, w1) = (code[0], code[1]);
    if decode_op(w0) != Opcode::GetPropIc || decode_b(w0) != 0 {
        return None;
    }
    let mid = decode_a(w0);
    if decode_op(w1) != Opcode::GetPropIc || decode_b(w1) != mid {
        return None;
    }
    let out = decode_a(w1);
    returns_reg(code, 2, out)
        .then(|| pack_plan(LEAF_THIS_PROP_PROP, decode_c(w0), decode_c(w1), 0, 0, 0, 0))
}

fn decode_this_prop_elem_arg(body: &ChunkBody) -> Option<u64> {
    let code = &body.code[..];
    if code.len() != 3 {
        return None;
    }
    let (w0, w1) = (code[0], code[1]);
    if decode_op(w0) != Opcode::GetPropIc || decode_b(w0) != 0 {
        return None;
    }
    let arr = decode_a(w0);
    let arg = decode_c(w1);
    if decode_op(w1) != Opcode::GetElem || decode_b(w1) != arr || !param_reg(body, arg) {
        return None;
    }
    let out = decode_a(w1);
    returns_reg(code, 2, out)
        .then(|| pack_plan(LEAF_THIS_PROP_ELEM_ARG, decode_c(w0), arg, 0, 0, 0, 0))
}

fn decode_set_this_prop(body: &ChunkBody) -> Option<u64> {
    let code = &body.code[..];
    let w0 = *code.first()?;
    if decode_op(w0) == Opcode::LoadPrim {
        let prim = decode_bx(w0);
        let r = decode_a(w0);
        let w1 = *code.get(1)?;
        if prim > 3 || code.len() != 3 || decode_op(w1) != Opcode::SetPropIc {
            return None;
        }
        if decode_a(w1) != 0 || decode_b(w1) != r || !returns_undefined(code, 2) {
            return None;
        }
        return Some(pack_plan(
            LEAF_SET_THIS_PROP,
            decode_c(w1),
            0,
            prim as u8,
            0,
            0,
            0,
        ));
    }
    if decode_op(w0) == Opcode::SetPropIc && decode_a(w0) == 0 {
        let arg = decode_b(w0);
        if code.len() != 2 || !param_reg(body, arg) || !returns_undefined(code, 1) {
            return None;
        }
        return Some(pack_plan(LEAF_SET_THIS_PROP, decode_c(w0), 1, arg, 0, 0, 0));
    }
    if !is_global_get(w0) {
        return None;
    }
    let g = decode_a(w0);
    if code.len() == 3 {
        let w1 = code[1];
        if decode_op(w1) == Opcode::SetPropIc
            && decode_a(w1) == 0
            && decode_b(w1) == g
            && returns_undefined(code, 2)
        {
            return Some(pack_plan(LEAF_SET_THIS_PROP, decode_c(w1), 2, 0, 0, 0, 0));
        }
    }
    if code.len() == 4 {
        let (w1, w2) = (code[1], code[2]);
        if decode_op(w1) == Opcode::GetPropIc
            && decode_b(w1) == g
            && decode_op(w2) == Opcode::SetPropIc
            && decode_a(w2) == 0
            && decode_b(w2) == decode_a(w1)
            && returns_undefined(code, 3)
        {
            return Some(pack_plan(
                LEAF_SET_THIS_PROP,
                decode_c(w2),
                3,
                0,
                decode_c(w1),
                0,
                0,
            ));
        }
    }
    None
}

fn decode_bit_assign_this_global(body: &ChunkBody) -> Option<u64> {
    let code = &body.code[..];
    if code.len() != 5 {
        return None;
    }
    let (w0, w1, w2, w3) = (code[0], code[1], code[2], code[3]);
    if decode_op(w0) != Opcode::GetPropIc || decode_b(w0) != 0 || !is_global_get(w1) {
        return None;
    }
    let (cur, g) = (decode_a(w0), decode_a(w1));
    if g == cur || decode_op(w3) != Opcode::SetPropIc || decode_a(w3) != 0 {
        return None;
    }
    let bit_op = match decode_op(w2) {
        Opcode::BitAnd => 0,
        Opcode::BitOr => 1,
        Opcode::BitXor => 2,
        _ => return None,
    };
    if decode_a(w2) != decode_b(w3)
        || decode_b(w2) != cur
        || decode_c(w2) != g
        || !returns_undefined(code, 4)
    {
        return None;
    }
    Some(pack_plan(
        LEAF_BIT_ASSIGN_THIS_GLOBAL,
        decode_c(w0),
        decode_c(w3),
        1,
        bit_op,
        0,
        0,
    ))
}

fn decode_bit_test_or_eq(body: &ChunkBody) -> Option<u64> {
    let code = &body.code[..];
    if code.len() != 10 && code.len() != 11 {
        return None;
    }
    let (w0, w1, w2, w3) = (code[0], code[1], code[2], code[3]);
    if decode_op(w0) != Opcode::GetPropIc || decode_b(w0) != 0 || !is_global_get(w1) {
        return None;
    }
    let (r1, r2) = (decode_a(w0), decode_a(w1));
    if decode_op(w2) != Opcode::BitAnd || decode_a(w2) != r1 || decode_b(w2) != r1 {
        return None;
    }
    if decode_c(w2) != r2 || decode_op(w3) != Opcode::BinaryConst {
        return None;
    }
    if decode_a(w3) != r1 || decode_b(w3) != r1 {
        return None;
    }
    let sub = decode_c(w3) & !BINARY_CONST_LEFT;
    if sub != BinaryConstOp::StrictNotEq as u8 && sub != BinaryConstOp::NotEq as u8 {
        return None;
    }
    if const_i32(body, code[4]) != Some(0) {
        return None;
    }
    let (w5, w6, w7) = (code[5], code[6], code[7]);
    if decode_op(w5) != Opcode::JmpIfTrue || decode_a(w5) != r1 {
        return None;
    }
    if decode_op(w6) != Opcode::GetPropIc || decode_b(w6) != 0 || decode_a(w6) != r1 {
        return None;
    }
    if !is_global_get(w7) || decode_a(w7) != r2 {
        return None;
    }
    let (is_strict, end_pc) = if code.len() == 11 {
        let w8 = code[8];
        let payload = code[9];
        if decode_op(w8) != Opcode::Ext || decode_a(w8) != ExtOp::Eq as u8 {
            return None;
        }
        if decode_bx(w8) != u16::from(r1) || payload as u8 != r1 || (payload >> 8) as u8 != r2 {
            return None;
        }
        (0u8, 10usize)
    } else {
        let w8 = code[8];
        if decode_op(w8) != Opcode::StrictEq
            || decode_a(w8) != r1
            || decode_b(w8) != r1
            || decode_c(w8) != r2
        {
            return None;
        }
        (1u8, 9usize)
    };
    if jump_target(code, 5, w5) != Some(end_pc as i64) || !returns_reg(code, end_pc, r1) {
        return None;
    }
    Some(pack_plan(
        LEAF_BIT_TEST_OR_EQ_THIS_GLOBAL,
        decode_c(w0),
        decode_c(w6),
        1,
        7,
        is_strict,
        0,
    ))
}

fn decode_cmp_this_global_prop(body: &ChunkBody) -> Option<u64> {
    let code = &body.code[..];
    if code.len() != 5 && code.len() != 6 {
        return None;
    }
    let (w0, w1, w2) = (code[0], code[1], code[2]);
    if decode_op(w0) != Opcode::GetPropIc || decode_b(w0) != 0 || !is_global_get(w1) {
        return None;
    }
    let (r1, r2) = (decode_a(w0), decode_a(w1));
    if r2 == r1 || decode_op(w2) != Opcode::GetPropIc {
        return None;
    }
    if decode_a(w2) != r2 || decode_b(w2) != r2 {
        return None;
    }
    let (cmp_op, ret_pc) = if code.len() == 5 {
        let w3 = code[3];
        let cmp_op = one_word_cmp(w3, r1, r1, r2)?;
        (cmp_op, 4usize)
    } else {
        let w3 = code[3];
        let cmp_op = ext_cmp(w3, code[4], r1, r1, r2)?;
        (cmp_op, 5usize)
    };
    if !returns_reg(code, ret_pc, r1) {
        return None;
    }
    Some(pack_plan(
        LEAF_CMP_THIS_GLOBAL_PROP,
        decode_c(w0),
        1,
        decode_c(w2),
        cmp_op,
        0,
        0,
    ))
}

fn one_word_cmp(word: u32, dest: u8, left: u8, right: u8) -> Option<u8> {
    let op = match decode_op(word) {
        Opcode::StrictEq => 2,
        Opcode::Lt => 4,
        Opcode::Le => 5,
        _ => return None,
    };
    (decode_a(word) == dest && decode_b(word) == left && decode_c(word) == right).then_some(op)
}

fn ext_cmp(word: u32, payload: u32, dest: u8, left: u8, right: u8) -> Option<u8> {
    if decode_op(word) != Opcode::Ext || decode_bx(word) != u16::from(dest) {
        return None;
    }
    if payload as u8 != left || (payload >> 8) as u8 != right {
        return None;
    }
    match decode_a(word) {
        x if x == ExtOp::Eq as u8 => Some(0),
        x if x == ExtOp::NotEq as u8 => Some(1),
        x if x == ExtOp::StrictNotEq as u8 => Some(3),
        x if x == ExtOp::Gt as u8 => Some(6),
        x if x == ExtOp::Ge as u8 => Some(7),
        _ => None,
    }
}

fn decode_select_this_global_prop(body: &ChunkBody) -> Option<u64> {
    let code = &body.code[..];
    if code.len() != 9 {
        return None;
    }
    let (w0, w1, w2, w3) = (code[0], code[1], code[2], code[3]);
    if decode_op(w0) != Opcode::GetPropIc || decode_b(w0) != 0 || !is_global_get(w1) {
        return None;
    }
    let (r1, r2) = (decode_a(w0), decode_a(w1));
    if r2 == r1 || decode_op(w2) != Opcode::GetPropIc {
        return None;
    }
    if decode_a(w2) != r2 || decode_b(w2) != r2 {
        return None;
    }
    let payload = code[4];
    if decode_op(w3) != Opcode::CmpJmp || decode_a(w3) != r1 || decode_b(w3) != r2 {
        return None;
    }
    let test = CompareTest::from_payload(payload)?;
    if matches!(
        test,
        CompareTest::Below
            | CompareTest::BelowOrEqual
            | CompareTest::Above
            | CompareTest::AboveOrEqual
            | CompareTest::SameType
    ) {
        return None;
    }
    if jump_target(code, 3, w3) != Some(7) {
        return None;
    }
    let (w5, w7) = (code[5], code[7]);
    if decode_op(w5) != Opcode::GetPropIc || decode_b(w5) != 0 {
        return None;
    }
    if decode_op(w7) != Opcode::GetPropIc || decode_b(w7) != 0 {
        return None;
    }
    let (r_a, r_b) = (decode_a(w5), decode_a(w7));
    if !returns_reg(code, 6, r_a) || !returns_reg(code, 8, r_b) {
        return None;
    }
    let (mut ic_true, mut ic_false) = (decode_c(w5), decode_c(w7));
    if payload & JUMP_WHEN_TRUE != 0 {
        core::mem::swap(&mut ic_true, &mut ic_false);
    }
    Some(pack_plan(
        LEAF_SELECT_THIS_GLOBAL_PROP,
        decode_c(w0),
        1,
        decode_c(w2),
        ic_true,
        ic_false,
        test as u8,
    ))
}

fn decode_cmp_arg_props(body: &ChunkBody) -> Option<u64> {
    let code = &body.code[..];
    if code.len() != 4 && code.len() != 5 {
        return None;
    }
    let (w0, w1) = (code[0], code[1]);
    if decode_op(w0) != Opcode::GetPropIc || decode_op(w1) != Opcode::GetPropIc {
        return None;
    }
    let (arg_a, arg_b) = (decode_b(w0), decode_b(w1));
    let (r_a, r_b) = (decode_a(w0), decode_a(w1));
    if r_a == r_b || !param_reg(body, arg_a) || !param_reg(body, arg_b) {
        return None;
    }
    let (cmp_op, ret_pc) = if code.len() == 4 {
        (one_word_cmp(code[2], r_a, r_a, r_b)?, 3usize)
    } else {
        (ext_cmp(code[2], code[3], r_a, r_a, r_b)?, 4usize)
    };
    if !returns_reg(code, ret_pc, r_a) {
        return None;
    }
    Some(pack_plan(
        LEAF_CMP_ARG_PROPS,
        arg_a,
        decode_c(w0),
        arg_b,
        decode_c(w1),
        cmp_op,
        0,
    ))
}

fn decode_inc_this_prop(body: &ChunkBody) -> Option<u64> {
    let code = &body.code[..];
    if code.len() != 4 && code.len() != 5 {
        return None;
    }
    let w0 = code[0];
    if decode_op(w0) != Opcode::GetPropIc || decode_b(w0) != 0 {
        return None;
    }
    let r_old = decode_a(w0);
    let (r_new, delta, set_pc) = if code.len() == 5 {
        let w1 = code[1];
        if decode_op(w1) != Opcode::BinaryConst || decode_b(w1) != r_old {
            return None;
        }
        let sub = decode_c(w1);
        if sub & BINARY_CONST_LEFT != 0 {
            return None;
        }
        let op = sub & !BINARY_CONST_LEFT;
        let constant = const_i32(body, code[2])?;
        if !(-127..=127).contains(&constant) {
            return None;
        }
        let delta = if op == BinaryConstOp::Add as u8 {
            constant
        } else if op == BinaryConstOp::Sub as u8 || op == BinaryConstOp::NumericSub as u8 {
            -constant
        } else {
            return None;
        };
        if delta == 0 {
            return None;
        }
        (decode_a(w1), delta, 3usize)
    } else {
        let w1 = code[1];
        if !matches!(decode_op(w1), Opcode::AddIntImm | Opcode::UpdateNumeric)
            || decode_b(w1) != r_old
        {
            return None;
        }
        let delta = i32::from(decode_imm8(w1));
        if delta == 0 {
            return None;
        }
        (decode_a(w1), delta, 2usize)
    };
    let w_set = code[set_pc];
    if decode_op(w_set) != Opcode::SetPropIc || decode_a(w_set) != 0 || decode_b(w_set) != r_new {
        return None;
    }
    let ret_pc = set_pc + 1;
    if ret_pc + 1 != code.len() {
        return None;
    }
    let w_ret = code[ret_pc];
    if decode_op(w_ret) != Opcode::Return {
        return None;
    }
    let ret_mode = if decode_bx(w_ret) == RETURN_UNDEFINED {
        2
    } else if decode_bx(w_ret) == 0 && decode_a(w_ret) == r_new {
        1
    } else if decode_bx(w_ret) == 0 && decode_a(w_ret) == r_old {
        0
    } else {
        return None;
    };
    Some(pack_plan(
        LEAF_INC_THIS_PROP,
        decode_c(w0),
        decode_c(w_set),
        delta as i8 as u8,
        ret_mode,
        0,
        0,
    ))
}

fn decode_arg_eq_consts(body: &ChunkBody) -> Option<u64> {
    let code = &body.code[..];
    let mut pc = 0usize;
    let mut count = 0usize;
    let mut dst = 0u8;
    let mut arg = 0u8;
    let mut consts = [0u8; 4];
    let mut jmps = [0usize; 3];
    let mut jmp_count = 0usize;
    while count < 4 {
        let w = *code.get(pc)?;
        if decode_op(w) != Opcode::BinaryConst {
            return None;
        }
        if count == 0 {
            dst = decode_a(w);
            arg = decode_b(w);
            if !param_reg(body, arg) {
                return None;
            }
        } else if decode_a(w) != dst || decode_b(w) != arg {
            return None;
        }
        let sub = decode_c(w) & !BINARY_CONST_LEFT;
        if sub != BinaryConstOp::StrictEq as u8 {
            return None;
        }
        let index = *code.get(pc + 1)?;
        if index > 255 || const_i32(body, index).is_none() {
            return None;
        }
        consts[count] = index as u8;
        count += 1;
        pc += 2;
        let &next = code.get(pc)?;
        if decode_op(next) == Opcode::Return {
            break;
        }
        if decode_op(next) != Opcode::JmpIfTrue || decode_a(next) != dst || jmp_count >= 3 {
            return None;
        }
        jmps[jmp_count] = pc;
        jmp_count += 1;
        pc += 1;
    }
    let end_pc = pc;
    if count < 2 || end_pc + 1 != code.len() || !returns_reg(code, end_pc, dst) {
        return None;
    }
    for j in 0..jmp_count {
        let jpc = jmps[j];
        let target = jump_target(code, jpc, code[jpc])?;
        let to_end = target == end_pc as i64;
        let to_jmp = (j + 1..jmp_count).any(|k| target == jmps[k] as i64);
        if !to_end && !to_jmp {
            return None;
        }
    }
    Some(pack_plan(
        LEAF_ARG_EQ_CONSTS,
        arg,
        count as u8,
        consts[0],
        consts[1],
        consts[2],
        consts[3],
    ))
}

fn in_range_consts(body: &ChunkBody, word: u32, pc: usize, op: u8, dst: u8, arg: u8) -> Option<u8> {
    if decode_op(word) != Opcode::BinaryConst || decode_a(word) != dst || decode_b(word) != arg {
        return None;
    }
    let sub = decode_c(word);
    if sub & BINARY_CONST_LEFT != 0 || (sub & !BINARY_CONST_LEFT) != op {
        return None;
    }
    let index = *body.code.get(pc + 1)?;
    if index > 255 || const_i32(body, index).is_none() {
        return None;
    }
    Some(index as u8)
}

fn decode_arg_in_ranges(body: &ChunkBody) -> Option<u64> {
    let code = &body.code[..];
    if code.len() != 6 && code.len() != 12 {
        return None;
    }
    let w0 = code[0];
    if decode_op(w0) != Opcode::BinaryConst {
        return None;
    }
    let (dst, arg) = (decode_a(w0), decode_b(w0));
    if !param_reg(body, arg) {
        return None;
    }
    let ge = BinaryConstOp::Ge as u8;
    let le = BinaryConstOp::Le as u8;
    let lo0 = in_range_consts(body, code[0], 0, ge, dst, arg)?;
    let hi0 = in_range_consts(body, code[3], 3, le, dst, arg)?;
    let w2 = code[2];
    if decode_op(w2) != Opcode::JmpIfFalse || decode_a(w2) != dst {
        return None;
    }
    if code.len() == 6 {
        if jump_target(code, 2, w2) != Some(5) || !returns_reg(code, 5, dst) {
            return None;
        }
        return Some(pack_plan(LEAF_ARG_IN_RANGES, arg, 1, lo0, hi0, 0, 0));
    }
    let w5 = code[5];
    let w8 = code[8];
    let target2 = jump_target(code, 2, w2)?;
    if target2 != 5 && target2 != 6 {
        return None;
    }
    if decode_op(w5) != Opcode::JmpIfTrue
        || decode_a(w5) != dst
        || jump_target(code, 5, w5) != Some(11)
    {
        return None;
    }
    if decode_op(w8) != Opcode::JmpIfFalse
        || decode_a(w8) != dst
        || jump_target(code, 8, w8) != Some(11)
    {
        return None;
    }
    let lo1 = in_range_consts(body, code[6], 6, ge, dst, arg)?;
    let hi1 = in_range_consts(body, code[9], 9, le, dst, arg)?;
    if !returns_reg(code, 11, dst) {
        return None;
    }
    Some(pack_plan(LEAF_ARG_IN_RANGES, arg, 2, lo0, hi0, lo1, hi1))
}

fn typeof_tail(code: &[u32], base: usize, end_pc: usize) -> Option<(u8, u8, u8)> {
    let w_true = *code.get(base)?;
    let r = decode_a(w_true);
    if decode_op(w_true) != Opcode::LoadPrim || decode_bx(w_true) != PrimKind::True as u16 {
        return None;
    }
    let w_cmp = *code.get(base + 1)?;
    let payload = *code.get(base + 2)?;
    if decode_op(w_cmp) != Opcode::CmpPrimJmp {
        return None;
    }
    if CompareTest::from_payload(payload) != Some(CompareTest::StrictEq)
        || payload & JUMP_WHEN_TRUE == 0
        || jump_target(code, base + 1, w_cmp) != Some(end_pc as i64)
    {
        return None;
    }
    let w_false = *code.get(base + 3)?;
    if decode_op(w_false) != Opcode::LoadPrim
        || decode_a(w_false) != r
        || decode_bx(w_false) != PrimKind::False as u16
    {
        return None;
    }
    if base + 4 != end_pc || !returns_reg(code, end_pc, r) {
        return None;
    }
    let prim = decode_bx(w_cmp);
    if prim > u16::from(u8::MAX) {
        return None;
    }
    Some((r, decode_a(w_cmp), prim as u8))
}

fn decode_typeof_arg(body: &ChunkBody) -> Option<u64> {
    let code = &body.code[..];
    if code.len() == 5 {
        let (_, arg, prim) = typeof_tail(code, 0, 4)?;
        if !param_reg(body, arg) {
            return None;
        }
        return Some(pack_plan(LEAF_TYPEOF_ARG, arg, prim, 0, 0, 0, 0));
    }
    if code.len() != 8 {
        return None;
    }
    let w0 = code[0];
    if decode_op(w0) != Opcode::BinaryConst {
        return None;
    }
    let sub = decode_c(w0) & !BINARY_CONST_LEFT;
    if sub != BinaryConstOp::StrictNotEq as u8 {
        return None;
    }
    if body.consts.get(code[1] as usize) != Some(&Value::NULL) {
        return None;
    }
    let r = decode_a(w0);
    let arg0 = decode_b(w0);
    let w2 = code[2];
    if decode_op(w2) != Opcode::JmpIfFalse || decode_a(w2) != r {
        return None;
    }
    if jump_target(code, 2, w2) != Some(7) {
        return None;
    }
    let (tail_r, arg, prim) = typeof_tail(code, 3, 7)?;
    if tail_r != r || arg != arg0 || !param_reg(body, arg) {
        return None;
    }
    Some(pack_plan(LEAF_TYPEOF_ARG, arg, prim, 1, 0, 0, 0))
}

pub(crate) fn decode_leaf_plan(body: &ChunkBody) -> Option<u64> {
    let flags = body.flags;
    let rejected = flags.has(
        ChunkFlags::CONSTRUCTOR
            | ChunkFlags::DERIVED_CTOR
            | ChunkFlags::NEEDS_ARGUMENTS
            | ChunkFlags::HAS_DYNAMIC_ENV
            | ChunkFlags::GENERATOR
            | ChunkFlags::ASYNC
            | ChunkFlags::BOUND,
    ) || !body.handlers().is_empty()
        || body.code.is_empty()
        || body.code.len() > 24;
    if rejected {
        return None;
    }
    decode_this_prop_prop(body)
        .or_else(|| decode_this_prop_elem_arg(body))
        .or_else(|| decode_set_this_prop(body))
        .or_else(|| decode_bit_assign_this_global(body))
        .or_else(|| decode_bit_test_or_eq(body))
        .or_else(|| decode_cmp_this_global_prop(body))
        .or_else(|| decode_select_this_global_prop(body))
        .or_else(|| decode_cmp_arg_props(body))
        .or_else(|| decode_inc_this_prop(body))
        .or_else(|| decode_arg_eq_consts(body))
        .or_else(|| decode_arg_in_ranges(body))
        .or_else(|| decode_typeof_arg(body))
}
