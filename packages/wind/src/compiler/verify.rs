// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Verifier opcode decode tables shared with the emitter.

use smallvec::SmallVec;

use crate::compiler::bytecode::{
    BINARY_CONST_LEFT, BinaryConstOp, ChunkBody, CompareTest, ExtOp, HAS_THROUGH_CACHE, IcKind,
    JUMP_WHEN_TRUE, Opcode, PRIM_NULLISH, PRIM_STRICT_NULLISH, PRIM_TYPE, PRIM_TYPE_LAST, PrimKind,
    SCOPE_FROM_CLOSURE, SPREAD_REST_MODE, WIDE_SLOT_BASE, YIELD_RETURN_PATH, decode_a, decode_b,
    decode_bx, decode_c, decode_imm8, decode_op, decode_sbx, decode_sjx, encode_abci,
};
use crate::compiler::case_table::strict_key;
use crate::error::{ErrorKind, JsError as CoreError};
use crate::parser::PError as JsError;
use crate::tuning;
use crate::value::Value;

pub(super) fn ext_op_from_byte(raw: u8) -> Option<ExtOp> {
    ExtOp::from_byte(raw)
}

pub(crate) fn instruction_words(word: u32) -> usize {
    match decode_op(word) {
        Opcode::CompileLazy
        | Opcode::Ext
        | Opcode::BinaryConst
        | Opcode::LtJmpFalseImm
        | Opcode::LeJmpFalseImm
        | Opcode::EqJmpFalseImm
        | Opcode::AddIntImmJmp
        | Opcode::UpdateNumericJmp
        | Opcode::CmpJmp
        | Opcode::CmpImmJmp
        | Opcode::CmpPrimJmp
        | Opcode::GetElemAt
        | Opcode::SetElemAt
        | Opcode::AddWrap
        | Opcode::CmpConstJmp
        | Opcode::StepLtJmp
        | Opcode::Switch
        | Opcode::SetGlobalSlot => 2,
        _ => 1,
    }
}

fn try_fuse_step_lt(code: &[u32], pc: usize, word: u32, target: usize) -> Option<u32> {
    if decode_op(word) != Opcode::UpdateNumeric || decode_imm8(word) != 1 {
        return None;
    }
    let a = decode_a(word);
    if decode_b(word) != a {
        return None;
    }
    let test_word = *code.get(target)?;
    if decode_op(test_word) != Opcode::LtJmpFalse || decode_a(test_word) != a {
        return None;
    }
    let b = decode_b(test_word);
    let exit = (target as i64) + 1 + i64::from(decode_imm8(test_word));
    let delta = (target as i64 + 1) - (pc as i64);
    if b == a || exit != (pc + 2) as i64 || !(-127..0).contains(&delta) {
        return None;
    }
    Some(encode_abci(Opcode::StepLtJmp, a, b, delta as i8))
}

pub(crate) fn fuse_superinstructions(body: &mut ChunkBody, jump_target: &mut Vec<bool>) {
    let len = body.code.len();
    if len < 2 {
        return;
    }
    let mut scan = 0usize;
    let mut candidate = false;
    while scan + 1 < len {
        let word = body.code[scan];
        if matches!(decode_op(word), Opcode::AddIntImm | Opcode::UpdateNumeric)
            && decode_op(body.code[scan + 1]) == Opcode::Jmp
        {
            candidate = true;
            break;
        }
        scan += instruction_words(word);
    }
    if !candidate {
        return;
    }
    jump_target.clear();
    jump_target.resize(len + 1, false);
    let mut pc = 0usize;
    while pc < len {
        let word = body.code[pc];
        let op = decode_op(word);
        let words = instruction_words(word);
        let mut target = None;
        match op {
            Opcode::Jmp => {
                target = Some((pc as i64) + 1 + i64::from(decode_sjx(word)));
            }
            Opcode::JmpIfFalse | Opcode::JmpIfTrue => {
                target = Some((pc as i64) + 1 + i64::from(decode_sbx(word)));
            }
            Opcode::LtJmpFalse | Opcode::LeJmpFalse | Opcode::EqJmpFalse => {
                target = Some((pc as i64) + 1 + i64::from(decode_imm8(word)));
            }
            Opcode::LtJmpFalseImm
            | Opcode::LeJmpFalseImm
            | Opcode::EqJmpFalseImm
            | Opcode::AddIntImmJmp
            | Opcode::UpdateNumericJmp
            | Opcode::CmpJmp
            | Opcode::CmpImmJmp
            | Opcode::CmpPrimJmp
            | Opcode::CmpConstJmp => {
                let payload = body.code.get(pc + 1).copied().unwrap_or(0);
                let delta = i64::from((payload as i32) << 8 >> 8);
                target = Some((pc as i64) + 2 + delta);
            }
            Opcode::StepLtJmp => {
                target = Some((pc as i64) + i64::from(decode_imm8(word)));
            }
            Opcode::Ext => {
                let payload = body.code.get(pc + 1).copied().unwrap_or(0);
                let raw = decode_a(word);
                if raw == ExtOp::FindScope as u8 {
                    let skip = (payload >> 24) as i64;
                    if skip != 0 {
                        target = Some((pc as i64) + 2 + skip);
                    }
                } else if matches!(
                    ExtOp::from_byte(raw),
                    Some(
                        ExtOp::IterNext
                            | ExtOp::ForInNext
                            | ExtOp::JmpIfNullish
                            | ExtOp::JmpIfNotNullish
                            | ExtOp::IterOpen
                            | ExtOp::IterStep
                            | ExtOp::IterSkipClose
                    )
                ) {
                    let delta = i64::from((payload as i32) << 8 >> 8);
                    target = Some((pc as i64) + 2 + delta);
                }
            }
            _ => {}
        }
        if let Some(target) = target
            && target >= 0
            && (target as usize) <= len
        {
            jump_target[target as usize] = true;
        }
        pc += words;
    }
    for handler in &body.handlers {
        for boundary in [
            handler.try_start as usize,
            handler.try_end as usize,
            handler.handler_pc as usize,
        ] {
            if boundary <= len {
                jump_target[boundary] = true;
            }
        }
    }
    // The code before this runs on its own, so an instruction cannot reach across.
    if (body.body_start as usize) <= len {
        jump_target[body.body_start as usize] = true;
    }
    let mut pc = 0usize;
    while pc + 1 < len {
        let word = body.code[pc];
        if matches!(decode_op(word), Opcode::AddIntImm | Opcode::UpdateNumeric)
            && !jump_target[pc + 1]
            && decode_op(body.code[pc + 1]) == Opcode::Jmp
        {
            let target = (pc as i64) + 2 + i64::from(decode_sjx(body.code[pc + 1]));
            if target >= 0
                && (target as usize) < pc
                && let Some(fused) = try_fuse_step_lt(&body.code, pc, word, target as usize)
            {
                body.code[pc] = fused;
                body.code[pc + 1] = 0;
                pc += 2;
                continue;
            }
            let delta = body.code[pc + 1] >> 8;
            let fused = match decode_op(word) {
                Opcode::UpdateNumeric => Opcode::UpdateNumericJmp,
                _ => Opcode::AddIntImmJmp,
            };
            body.code[pc] = (word & !0xFF) | fused as u32;
            body.code[pc + 1] = delta;
            pc += 2;
            continue;
        }
        pc += instruction_words(word);
    }
}

fn invalid(message: impl Into<String>) -> JsError {
    JsError::new(ErrorKind::InternalError, message)
}

#[inline]
fn check_reg(reg: u8, max_regs: u16) -> Result<(), JsError> {
    if u16::from(reg) < max_regs {
        return Ok(());
    }
    Err(reg_oob_error(reg, max_regs))
}

#[inline]
fn check_reg2(a: u8, b: u8, max_regs: u16) -> Result<(), JsError> {
    if u16::from(a) < max_regs && u16::from(b) < max_regs {
        return Ok(());
    }
    Err(regs_oob2_error(a, b, max_regs))
}

#[cold]
#[inline(never)]
fn regs_oob2_error(a: u8, b: u8, max_regs: u16) -> JsError {
    let reg = if u16::from(a) >= max_regs { a } else { b };
    reg_oob_error(reg, max_regs)
}

#[inline]
fn check_reg3(a: u8, b: u8, c: u8, max_regs: u16) -> Result<(), JsError> {
    if u16::from(a) < max_regs && u16::from(b) < max_regs && u16::from(c) < max_regs {
        return Ok(());
    }
    Err(regs_oob3_error(a, b, c, max_regs))
}

#[cold]
#[inline(never)]
fn regs_oob3_error(a: u8, b: u8, c: u8, max_regs: u16) -> JsError {
    let reg = if u16::from(a) >= max_regs {
        a
    } else if u16::from(b) >= max_regs {
        b
    } else {
        c
    };
    reg_oob_error(reg, max_regs)
}

#[cold]
#[inline(never)]
fn reg_oob_error(reg: u8, max_regs: u16) -> JsError {
    invalid(format!(
        "register r{reg} out of bounds (max_regs={max_regs})"
    ))
}

#[inline]
fn check_window(base: u8, count: u16, max_regs: u16) -> Result<(), JsError> {
    let end = usize::from(base) + usize::from(count);
    if end <= usize::from(max_regs) && end <= 256 {
        return Ok(());
    }
    Err(window_oob_error(base, count))
}

#[cold]
#[inline(never)]
fn window_oob_error(base: u8, count: u16) -> JsError {
    invalid(format!("register window r{base}..+{count} out of bounds"))
}

#[inline]
fn check_index(idx: u32, len: usize, what: &str) -> Result<(), JsError> {
    if (idx as usize) < len {
        return Ok(());
    }
    Err(index_oob_error(idx, what))
}

#[cold]
#[inline(never)]
fn index_oob_error(idx: u32, what: &str) -> JsError {
    invalid(format!("{what} index {idx} out of bounds"))
}

fn verify_ext(
    body: &ChunkBody,
    word: u32,
    payload: u32,
    pc: usize,
    jumps: &mut SmallVec<[(usize, i64); 8]>,
) -> Result<(), JsError> {
    let raw = decode_a(word);
    let op = ext_op_from_byte(raw)
        .ok_or_else(|| invalid(format!("unknown Ext sub-opcode {raw} at pc {pc}")))?;
    let arg0 = decode_bx(word);
    let max = body.max_regs;
    let b0 = (payload & 0xFF) as u8;
    let b1 = ((payload >> 8) & 0xFF) as u8;
    let b2 = ((payload >> 16) & 0xFF) as u8;
    let atom_idx = payload >> 8;
    match op {
        ExtOp::Nop | ExtOp::Debugger | ExtOp::InitFields => {}
        ExtOp::PushScope => {
            check_reg(arg0 as u8, max)?;
            if b0 != 0xFF {
                check_reg(b0, max)?;
            }
            if b1 != SCOPE_FROM_CLOSURE {
                check_reg(b1, max)?;
            }
        }
        ExtOp::FindScope => {
            check_reg(arg0 as u8, max)?;
            let source = (arg0 >> 8) as u8;
            if source != SCOPE_FROM_CLOSURE {
                check_reg(source, max)?;
            }
            check_index(payload & 0xFFFF, body.atoms.len(), "atom")?;
            let skip = (payload >> 24) as i64;
            if skip != 0 {
                jumps.push((pc, (pc as i64) + 2 + skip));
            }
        }
        ExtOp::ScopeGet | ExtOp::ScopeDelete | ExtOp::ScopeSet => {
            check_reg2(arg0 as u8, (arg0 >> 8) as u8, max)?;
            check_index(payload & 0xFFFF, body.atoms.len(), "atom")?;
        }
        ExtOp::ScopeThis => check_reg(arg0 as u8, max)?,
        ExtOp::GlobalDelete => {
            check_reg(arg0 as u8, max)?;
            check_index(payload & 0xFFFF, body.atoms.len(), "atom")?;
        }
        ExtOp::VariableScope => {
            check_reg(arg0 as u8, max)?;
            let source = (arg0 >> 8) as u8;
            if source != SCOPE_FROM_CLOSURE {
                check_reg(source, max)?;
            }
            check_index(payload & 0xFFFF, body.atoms.len(), "atom")?;
        }
        ExtOp::Pow
        | ExtOp::Eq
        | ExtOp::NotEq
        | ExtOp::StrictNotEq
        | ExtOp::Gt
        | ExtOp::Ge
        | ExtOp::In
        | ExtOp::InstanceOf => {
            check_reg3(arg0 as u8, b0, b1, max)?;
        }
        ExtOp::BitNot
        | ExtOp::Pos
        | ExtOp::TypeOf
        | ExtOp::ToObject
        | ExtOp::ToPropertyKey
        | ExtOp::SetHomeObject => {
            check_reg2(arg0 as u8, b0, max)?;
        }
        ExtOp::Await => {
            check_reg3(arg0 as u8, b0, b1.saturating_sub(1), max)?;
        }
        ExtOp::Yield | ExtOp::YieldStar => {
            check_reg2(arg0 as u8, b0, max)?;
            if arg0 & YIELD_RETURN_PATH != 0
                && (pc + 3 >= body.code.len() || decode_op(body.code[pc + 2]) != Opcode::Jmp)
            {
                return Err(invalid("missing generator return path"));
            }
        }
        ExtOp::TypeOfGlobal
        | ExtOp::SetGlobalIc
        | ExtOp::DeclareGlobalVar
        | ExtOp::DeclareGlobalLex => {
            if matches!(op, ExtOp::TypeOfGlobal | ExtOp::SetGlobalIc) {
                check_reg(arg0 as u8, max)?;
            }
            check_index(payload & 0xFFFF, body.atoms.len(), "atom")?;
        }
        ExtOp::DeleteProp | ExtOp::GetSuperProp => {
            check_reg2(arg0 as u8, b0, max)?;
            check_index(atom_idx, body.atoms.len(), "atom")?;
        }
        ExtOp::CreatePrivateKey => {
            check_reg(arg0 as u8, max)?;
        }
        ExtOp::HasPrivateKey if (payload >> 24) as u8 == HAS_THROUGH_CACHE => {
            check_reg2(arg0 as u8, b0, max)?;
            check_index(u32::from(b1), body.ics.len(), "ic")?;
        }
        ExtOp::GetPrivateKey | ExtOp::HasPrivateKey => {
            check_reg3(arg0 as u8, b0, b1, max)?;
        }
        ExtOp::SetPrivateKey => {
            check_reg3(b0, b1, b2, max)?;
        }
        ExtOp::DefinePrivateKey => {
            check_reg3(b0, b1, b2, max)?;
        }
        ExtOp::GetSuperElem | ExtOp::SetSuperElem => {
            check_reg3(arg0 as u8, b0, b1, max)?;
            check_reg(b2, max)?;
        }
        ExtOp::DeleteElem | ExtOp::SetProto | ExtOp::CopyDataProps | ExtOp::DefineComputedProp => {
            check_reg3(arg0 as u8, b0, b1, max)?;
            if op == ExtOp::DefineComputedProp {
                check_reg(b2, max)?;
            }
        }
        ExtOp::NewClosure => {
            check_reg(arg0 as u8, max)?;
            check_index(payload & 0xFFFF, body.child_chunks.len(), "child chunk")?;
            let source = ((payload >> 16) & 0xFF) as u8;
            if source != 0 && source != SCOPE_FROM_CLOSURE {
                check_reg(source, max)?;
            }
        }
        ExtOp::NewArray | ExtOp::NewArrayWithSpread => {
            check_reg(arg0 as u8, max)?;
            let start = b0;
            let count = payload >> 8;
            if count > u32::from(u8::MAX) {
                return Err(invalid("array count out of range"));
            }
            check_window(start, count as u16, max)?;
        }
        ExtOp::NewRegExp => {
            check_reg(arg0 as u8, max)?;
            check_index(payload & 0xFFFF, body.consts.len(), "const")?;
            check_index(payload >> 16, body.consts.len(), "const")?;
        }
        ExtOp::LoadConstWide => {
            if arg0 >= 256 {
                return Err(invalid("wide const operand out of range"));
            }
            check_reg(arg0 as u8, max)?;
            check_index(payload, body.consts.len(), "const")?;
        }
        ExtOp::NewRegExpRegs => {
            check_reg(arg0 as u8, max)?;
            check_reg((arg0 >> 8) as u8, max)?;
            check_reg(b0, max)?;
        }
        ExtOp::Throw | ExtOp::CheckTdz | ExtOp::CheckObject => {
            check_reg(arg0 as u8, max)?;
        }
        ExtOp::CloseUpvals => {
            check_reg(arg0 as u8, max)?;
            let wide = u32::from(WIDE_SLOT_BASE)..=u32::from(u16::MAX);
            if payload != 0 && !wide.contains(&payload) {
                return Err(invalid("CloseUpvals wide start out of range"));
            }
        }
        ExtOp::GetIter | ExtOp::ForInStart | ExtOp::IterClose => {
            check_reg2(arg0 as u8, b0, max)?;
        }
        ExtOp::IterNext | ExtOp::ForInNext => {
            check_reg2((arg0 & 0xFF) as u8, (arg0 >> 8) as u8, max)?;
            let delta = sign_extend_24(payload);
            jumps.push((pc, (pc as i64) + 2 + delta));
        }
        ExtOp::IterOpen | ExtOp::IterStep | ExtOp::IterSkipClose => {
            check_reg(arg0 as u8, max)?;
            if (arg0 >> 8) + 2 >= max {
                return Err(invalid("iterator registers out of range"));
            }
            jumps.push((pc, (pc as i64) + 2 + sign_extend_24(payload)));
        }
        ExtOp::IterStepPair => {
            if u16::from(arg0 as u8) + 1 >= max || (arg0 >> 8) + 2 >= max {
                return Err(invalid("iterator registers out of range"));
            }
            jumps.push((pc, (pc as i64) + 2 + sign_extend_24(payload)));
        }
        ExtOp::DefineDataProp | ExtOp::DefineGetter | ExtOp::DefineSetter => {
            check_reg2(b0, b1, max)?;
            check_index(payload >> 16, body.atoms.len(), "atom")?;
        }
        ExtOp::SuperConstruct
        | ExtOp::DynamicImport
        | ExtOp::CallSpread
        | ExtOp::ConstructSpread => {
            check_reg2(arg0 as u8, (payload >> 24) as u8, max)?;
            if matches!(op, ExtOp::CallSpread | ExtOp::ConstructSpread) && b2 == SPREAD_REST_MODE {
                check_reg((arg0 >> 8) as u8, max)?;
            }
            let start = b0;
            let argc = b1;
            check_window(start, u16::from(argc), max)?;
        }
        ExtOp::CallDirectEval => {
            check_reg(arg0 as u8, max)?;
            let source = (arg0 >> 8) as u8;
            if source != SCOPE_FROM_CLOSURE {
                check_reg(source, max)?;
            }
            check_window(arg0 as u8, u16::from(b0) + 2, max)?;
            check_index(payload >> 16, body.consts.len(), "const")?;
        }
        ExtOp::CreateClass => {
            check_reg(arg0 as u8, max)?;
            check_index(payload & 0xFFFF, body.child_chunks.len(), "child chunk")?;
            let heritage = payload >> 16;
            if heritage != 0xFFFF {
                check_reg(heritage as u8, max)?;
            }
        }
        ExtOp::GetNewTarget
        | ExtOp::GetImportMeta
        | ExtOp::CreateArguments
        | ExtOp::GetSuperBase => {
            check_reg(arg0 as u8, max)?;
        }
        ExtOp::GetArgumentsLength => {
            check_reg(arg0 as u8, max)?;
            if (arg0 >> 8) != 0 {
                check_reg((arg0 >> 8) as u8, max)?;
            }
        }
        ExtOp::GetArgument => {
            check_reg(arg0 as u8, max)?;
            check_reg((arg0 >> 8) as u8, max)?;
            if payload & crate::vm::arguments::ARG_INDEX_IMM == 0 {
                check_reg(b0, max)?;
            }
        }
        ExtOp::RestParams | ExtOp::TemplateConcat => {
            check_reg(arg0 as u8, max)?;
            if op == ExtOp::TemplateConcat {
                check_window(b0, u16::from(b1), max)?;
            }
        }
        ExtOp::JmpIfNullish | ExtOp::JmpIfNotNullish => {
            check_reg(arg0 as u8, max)?;
            let delta = sign_extend_24(payload);
            jumps.push((pc, (pc as i64) + 2 + delta));
        }
        ExtOp::GetWideLocal | ExtOp::SetWideLocal => {
            if arg0 >= 256 || payload > u32::from(u16::MAX) {
                return Err(invalid("wide local operand out of range"));
            }
            check_reg(arg0 as u8, max)?;
            if (payload as usize) >= usize::from(max) {
                return Err(invalid(format!(
                    "wide local slot {payload} out of bounds (max_regs={max})"
                )));
            }
        }
        ExtOp::GetTemplate => {
            check_reg((arg0 & 0xFF) as u8, max)?;
            let first = (payload & 0xFFFF) | (u32::from(arg0 >> 8) << 16);
            check_index(first, body.consts.len(), "const")?;
            let last = first as usize + 2 * ((payload >> 16) as usize);
            if last >= body.consts.len() {
                return Err(invalid("template const range out of bounds"));
            }
        }
    }
    Ok(())
}

fn sign_extend_24(value: u32) -> i64 {
    let raw = (value & 0x00FF_FFFF) as i32;
    i64::from((raw << 8) >> 8)
}

#[inline]
fn verify_instruction(
    body: &ChunkBody,
    pc: usize,
    jumps: &mut SmallVec<[(usize, i64); 8]>,
) -> Result<usize, JsError> {
    let word = body.code[pc];
    let op = decode_op(word);
    let max = body.max_regs;
    let a = decode_a(word);
    let b = decode_b(word);
    let c = decode_c(word);
    match op {
        Opcode::Mov => {
            // The source may be a slot above the 256 that other operands can name, so all 16 bits
            // count here.
            check_reg(a, max)?;
            if decode_bx(word) >= max {
                return Err(invalid("copied register out of bounds"));
            }
        }
        Opcode::KeepArguments => check_reg2(a, b, max)?,
        Opcode::LoadConst => {
            check_reg(a, max)?;
            check_index(u32::from(decode_bx(word)), body.consts.len(), "const")?;
        }
        Opcode::LoadSmi => check_reg(a, max)?,
        Opcode::LoadPrim => {
            check_reg(a, max)?;
            if decode_bx(word) > PrimKind::This as u16 {
                return Err(invalid("invalid PrimKind immediate"));
            }
        }
        Opcode::Add
        | Opcode::Sub
        | Opcode::Mul
        | Opcode::Div
        | Opcode::Mod
        | Opcode::BitAnd
        | Opcode::BitOr
        | Opcode::BitXor
        | Opcode::Shl
        | Opcode::Shr
        | Opcode::Ushr
        | Opcode::StrictEq
        | Opcode::Lt
        | Opcode::Le => {
            check_reg3(a, b, c, max)?;
        }
        Opcode::AddIntImm
        | Opcode::UpdateNumeric
        | Opcode::BitAndImm
        | Opcode::BitOrImm
        | Opcode::BitXorImm
        | Opcode::ShlImm
        | Opcode::ShrImm
        | Opcode::UshrImm
        | Opcode::MulImm => {
            check_reg2(a, b, max)?;
        }
        Opcode::BinaryConst => {
            if pc + 1 >= body.code.len() {
                return Err(invalid("truncated BinaryConst instruction"));
            }
            check_reg2(a, b, max)?;
            if BinaryConstOp::from_u8(c & !BINARY_CONST_LEFT).is_none() {
                return Err(invalid("invalid BinaryConst sub-opcode"));
            }
            check_index(body.code[pc + 1], body.consts.len(), "const")?;
            return Ok(pc + 2);
        }
        Opcode::Neg | Opcode::Not => {
            check_reg(a, max)?;
            if decode_bx(word) >= max {
                return Err(invalid("unary operand register out of bounds"));
            }
        }
        Opcode::Jmp => {
            let target = (pc as i64) + 1 + i64::from(decode_sjx(word));
            jumps.push((pc, target));
        }
        Opcode::JmpIfFalse | Opcode::JmpIfTrue => {
            check_reg(a, max)?;
            let target = (pc as i64) + 1 + i64::from(decode_sbx(word));
            jumps.push((pc, target));
        }
        Opcode::LtJmpFalse | Opcode::LeJmpFalse | Opcode::EqJmpFalse => {
            check_reg2(a, b, max)?;
            let target = (pc as i64) + 1 + i64::from(decode_imm8(word));
            jumps.push((pc, target));
        }
        Opcode::GetPropIc | Opcode::SetPropIc | Opcode::DefinePropIc => {
            check_reg2(a, b, max)?;
            check_index(u32::from(c), body.ics.len(), "ic")?;
        }
        Opcode::GetElem | Opcode::GetElemRef | Opcode::SetElem => {
            check_reg3(a, b, c, max)?;
        }
        // Stored code can come from a build that has this instruction. The interpreter loop would
        // end there without an error.
        Opcode::AddWrap if !tuning::WRAPPED_SUMS => {
            return Err(invalid("wrapped sums are switched off"));
        }
        Opcode::GetElemAt | Opcode::SetElemAt | Opcode::AddWrap => {
            if pc + 1 >= body.code.len() {
                return Err(invalid("truncated instruction with a computed operand"));
            }
            check_reg3(a, b, c, max)?;
            return Ok(pc + 2);
        }
        Opcode::GetGlobalIc => {
            check_reg(a, max)?;
            check_index(u32::from(decode_bx(word)), body.atoms.len(), "atom")?;
        }
        Opcode::GetGlobalSlot => check_reg(a, max)?,
        Opcode::SetGlobalSlot => {
            let Some(&name) = body.code.get(pc + 1) else {
                return Err(invalid("truncated SetGlobalSlot instruction"));
            };
            check_reg(a, max)?;
            check_index(name & 0xFFFF, body.atoms.len(), "atom")?;
            return Ok(pc + 2);
        }
        Opcode::GetUpval | Opcode::SetUpval => {
            check_reg(a, max)?;
            check_index(u32::from(decode_bx(word)), body.upvalues.len(), "upvalue")?;
        }
        Opcode::Call => {
            check_window(a, u16::from(b) + 2, max)?;
        }
        Opcode::CallMethodIc => {
            check_window(a, u16::from(b) + 2, max)?;
            check_index(u32::from(c), body.ics.len(), "ic")?;
        }
        Opcode::Construct => {
            check_window(a, u16::from(b) + 1, max)?;
        }
        Opcode::ApplyArguments => {
            check_window(a, 4, max)?;
            check_reg(b, max)?;
        }
        Opcode::Return => check_reg(a, max)?,
        Opcode::NewObject => {
            check_reg(a, max)?;
            if decode_bx(word) >> 14 > 3 {
                return Err(invalid("invalid NewObject slab class"));
            }
        }
        Opcode::LtJmpFalseImm | Opcode::LeJmpFalseImm | Opcode::EqJmpFalseImm => {
            if pc + 1 >= body.code.len() {
                return Err(invalid("truncated fused immediate compare"));
            }
            check_reg(a, max)?;
            let delta = sign_extend_24(body.code[pc + 1]);
            jumps.push((pc, (pc as i64) + 2 + delta));
            return Ok(pc + 2);
        }
        Opcode::CmpJmp | Opcode::CmpImmJmp | Opcode::CmpPrimJmp => {
            let Some(&payload) = body.code.get(pc + 1) else {
                return Err(invalid("truncated compare-and-jump instruction"));
            };
            check_reg(a, max)?;
            if op == Opcode::CmpJmp {
                check_reg(b, max)?;
            }
            let prim = matches!(
                decode_bx(word),
                0..=3 | PRIM_NULLISH | PRIM_STRICT_NULLISH | PRIM_TYPE..=PRIM_TYPE_LAST
            );
            if CompareTest::from_payload(payload).is_none() || (op == Opcode::CmpPrimJmp && !prim) {
                return Err(invalid("invalid comparison"));
            }
            jumps.push((pc, (pc as i64) + 2 + sign_extend_24(payload)));
            return Ok(pc + 2);
        }
        Opcode::CmpConstJmp => {
            let Some(&payload) = body.code.get(pc + 1) else {
                return Err(invalid("truncated compare-and-jump instruction"));
            };
            check_reg(a, max)?;
            check_index(u32::from(decode_bx(word)), body.consts.len(), "const")?;
            let constant = body.consts[usize::from(decode_bx(word))];
            // The interpreter adds the distance as it is, so it cannot be negative.
            // Nothing else fits into the word besides the wanted result.
            if payload & !JUMP_WHEN_TRUE >= 1 << 23 || !is_strict_key(constant) {
                return Err(invalid("invalid comparison"));
            }
            jumps.push((pc, (pc as i64) + 2 + sign_extend_24(payload)));
            return Ok(pc + 2);
        }
        Opcode::Switch => {
            check_reg(a, max)?;
            verify_switch(body, pc, usize::from(decode_bx(word)) + 1)?;
            return Ok(pc + 2);
        }
        Opcode::LoadPrims => {
            check_window(a, u16::from(b), max)?;
            if c != PrimKind::Undefined as u8 && c != PrimKind::Empty as u8 {
                return Err(invalid("invalid PrimKind immediate"));
            }
        }
        Opcode::AddIntImmJmp | Opcode::UpdateNumericJmp => {
            if pc + 1 >= body.code.len() {
                return Err(invalid("truncated AddIntImmJmp instruction"));
            }
            check_reg2(a, b, max)?;
            let delta = sign_extend_24(body.code[pc + 1]);
            jumps.push((pc, (pc as i64) + 2 + delta));
            return Ok(pc + 2);
        }
        Opcode::StepLtJmp => {
            if pc + 1 >= body.code.len() {
                return Err(invalid("truncated StepLtJmp instruction"));
            }
            check_reg2(a, b, max)?;
            let delta = i64::from(decode_imm8(word));
            if delta >= 0 {
                return Err(invalid("StepLtJmp jump must be backward"));
            }
            let body_target = (pc as i64) + delta;
            jumps.push((pc, body_target));
            jumps.push((pc, body_target - 1));
            return Ok(pc + 2);
        }
        Opcode::CompileLazy => {
            if pc + 1 >= body.code.len() {
                return Err(invalid("truncated CompileLazy instruction"));
            }
            return Ok(pc + 2);
        }
        Opcode::Invalid => return Err(invalid("invalid opcode")),
        Opcode::Ext => {
            if pc + 1 >= body.code.len() {
                return Err(invalid("truncated Ext instruction"));
            }
            verify_ext(body, word, body.code[pc + 1], pc, jumps)?;
            return Ok(pc + 2);
        }
    }
    Ok(pc + 1)
}

/// The interpreter reads one of the constants and then one of the jumps without another check.
/// The jumps are ordinary instructions, whose targets are checked like those of all others.
fn verify_switch(body: &ChunkBody, pc: usize, slots: usize) -> Result<(), JsError> {
    let cases = body.code.get(pc + 1).and_then(|&first| {
        let first = first as usize;
        body.consts.get(first..first.checked_add(slots)?)
    });
    let jumps = body.code.get(pc + 2..pc + 3 + slots);
    if slots.is_power_of_two()
        && cases.is_some_and(|cases| cases.iter().all(|&case| is_strict_key(case)))
        && jumps.is_some_and(|jumps| jumps.iter().all(|&word| decode_op(word) == Opcode::Jmp))
    {
        return Ok(());
    }
    Err(invalid(format!("invalid switch table at pc {pc}")))
}

/// The interpreter takes equal bits for equal values, which is wrong for NaN. It also does not
/// compare the integer 0 with a constant that has other bits, although -0 would be equal to it.
fn is_strict_key(constant: Value) -> bool {
    strict_key(constant) == Some(constant)
}

/// Verifies one compiled chunk's registers, indices, jumps, and handler ranges.
pub fn verify_chunk(body: &ChunkBody) -> Result<(), CoreError> {
    verify_chunk_inner(body).map_err(JsError::into_inner)
}

#[inline(never)]
pub(crate) fn verify_chunk_inner(body: &ChunkBody) -> Result<(), JsError> {
    if body.max_regs == 0 {
        return Err(invalid(format!(
            "invalid max_regs {} (expected 1..=65535)",
            body.max_regs
        )));
    }
    if !body.spans.is_empty() && body.spans.len() != body.code.len() {
        return Err(invalid("span table length does not match code length"));
    }
    let mut boundaries: SmallVec<[u64; 4]> = SmallVec::new();
    let words = body.code.len().div_ceil(64) + 1;
    boundaries.resize(words, 0);
    let mut jumps: SmallVec<[(usize, i64); 8]> = SmallVec::new();
    let mut pc = 0usize;
    while pc < body.code.len() {
        boundaries[pc >> 6] |= 1u64 << (pc & 63);
        pc = verify_instruction(body, pc, &mut jumps)?;
    }
    if pc != body.code.len() {
        return Err(invalid("instruction extends past end of code"));
    }
    boundaries[body.code.len() >> 6] |= 1u64 << (body.code.len() & 63);
    let is_boundary = |pc: usize| boundaries[pc >> 6] & (1u64 << (pc & 63)) != 0;
    for (pc, target) in jumps {
        if target < 0 || target >= body.code.len() as i64 {
            return Err(invalid(format!(
                "jump at pc {pc} targets {target} outside code"
            )));
        }
        if !is_boundary(target as usize) {
            return Err(invalid(format!(
                "jump at pc {pc} targets non-instruction boundary {target}"
            )));
        }
    }
    for (index, handler) in body.handlers.iter().enumerate() {
        let start = handler.try_start as usize;
        let end = handler.try_end as usize;
        let handler_pc = handler.handler_pc as usize;
        if start > end || end > body.code.len() {
            return Err(invalid(format!(
                "exception handler {index} range out of bounds"
            )));
        }
        if !is_boundary(start) || !is_boundary(end) {
            return Err(invalid(format!(
                "exception handler {index} range not on instruction boundary"
            )));
        }
        if handler_pc >= body.code.len() || !is_boundary(handler_pc) {
            return Err(invalid(format!(
                "exception handler {index} handler_pc invalid"
            )));
        }
        check_reg(handler.catch_reg, body.max_regs)?;
    }
    for (index, ic) in body.ics.iter().enumerate() {
        if ic.kind() == IcKind::Polymorphic {
            check_index(ic.slot_or_pic, body.pics.len(), "pic")?;
        }
        if let Some(place) = ic.private_place() {
            check_index(place & 0xFFFF, body.upvalues.len(), "upvalue")?;
        }
        if index >= 256 {
            return Err(invalid("inline cache table exceeds 8-bit index limit"));
        }
    }
    for pic in &body.pics {
        if pic.len as usize > pic.entries.len() {
            return Err(invalid("pic entry length out of bounds"));
        }
    }
    Ok(())
}
