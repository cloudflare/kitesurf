// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Verifier opcode decode tables shared with the emitter.

use smallvec::SmallVec;

use crate::compiler::bytecode::{
    BINARY_CONST_LEFT, BinaryConstOp, ChunkBody, CompareTest, ExtOp, HAS_THROUGH_CACHE, IcKind,
    ITER_STEP_SKIP_DONE, InlineCache, JUMP_WHEN_TRUE, Opcode, PRIM_NULLISH, PRIM_STRICT_NULLISH,
    PRIM_TYPE, PRIM_TYPE_LAST, PicEntry, PrimKind, REGEXP_REPLACE_LIT, REGEXP_TEST_LIT,
    RETURN_ITER_RESULT, RETURN_UNDEFINED, SCOPE_FROM_CLOSURE, SPREAD_REST_MODE, SPREAD_TAIL_MODE,
    TYPEOF_SWITCH_TABLE, WIDE_SLOT_BASE, YIELD_RETURN_PATH, decode_a, decode_b, decode_bx,
    decode_c, decode_imm8, decode_op, decode_sbx, decode_sjx,
};
use crate::compiler::case_table::strict_key;
use crate::error::{ErrorKind, JsError as CoreError, push_u64};
use crate::parser::PError as JsError;
use crate::tuning;
use crate::value::Value;

mod fuse;
pub(crate) use fuse::fuse_superinstructions;

#[optimize(size)]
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

#[optimize(size)]
fn ext_jumps(raw: u8) -> bool {
    matches!(
        ExtOp::from_byte(raw),
        Some(
            ExtOp::IterNext
                | ExtOp::ForInNext
                | ExtOp::JmpIfNullish
                | ExtOp::JmpIfNotNullish
                | ExtOp::IterOpen
                | ExtOp::IterStep
                | ExtOp::IterSkipClose
                | ExtOp::IterStepPair
                | ExtOp::AsyncIterOpen
                | ExtOp::AsyncIterStep
                | ExtOp::UnpackArray
        )
    )
}

#[optimize(size)]
fn invalid(message: impl Into<String>) -> JsError {
    JsError::new(ErrorKind::InternalError, message)
}

#[inline(always)]
fn check_reg(reg: u8, max_regs: u16) -> Result<(), JsError> {
    if u16::from(reg) < max_regs {
        return Ok(());
    }
    Err(reg_oob_error(&[reg], max_regs))
}

#[inline(always)]
fn check_reg2(a: u8, b: u8, max_regs: u16) -> Result<(), JsError> {
    if u16::from(a.max(b)) < max_regs {
        return Ok(());
    }
    Err(reg_oob_error(&[a, b], max_regs))
}

#[inline(always)]
fn check_reg3(a: u8, b: u8, c: u8, max_regs: u16) -> Result<(), JsError> {
    if u16::from(a.max(b).max(c)) < max_regs {
        return Ok(());
    }
    Err(reg_oob_error(&[a, b, c], max_regs))
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn reg_oob_error(regs: &[u8], max_regs: u16) -> JsError {
    let reg = regs
        .iter()
        .copied()
        .find(|&reg| u16::from(reg) >= max_regs)
        .unwrap_or(0);
    let mut message = String::with_capacity(48);
    message.push_str("register r");
    push_u64(&mut message, u64::from(reg));
    message.push_str(" out of bounds (max_regs=");
    push_u64(&mut message, u64::from(max_regs));
    message.push(')');
    invalid(message)
}

#[inline(always)]
fn check_window(base: u8, count: u16, max_regs: u16) -> Result<(), JsError> {
    let end = usize::from(base) + usize::from(count);
    if end <= usize::from(max_regs) && end <= 256 {
        return Ok(());
    }
    Err(window_oob_error(base, count))
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn window_oob_error(base: u8, count: u16) -> JsError {
    let mut message = String::with_capacity(48);
    message.push_str("register window r");
    push_u64(&mut message, u64::from(base));
    message.push_str("..+");
    push_u64(&mut message, u64::from(count));
    message.push_str(" out of bounds");
    invalid(message)
}

#[inline(always)]
fn check_index(idx: u32, len: usize, what: &str) -> Result<(), JsError> {
    if (idx as usize) < len {
        return Ok(());
    }
    Err(index_oob_error(idx, what))
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn index_oob_error(idx: u32, what: &str) -> JsError {
    let mut message = String::with_capacity(what.len() + 32);
    message.push_str(what);
    message.push_str(" index ");
    push_u64(&mut message, u64::from(idx));
    message.push_str(" out of bounds");
    invalid(message)
}

#[inline]
#[optimize(size)]
fn second_word(body: &ChunkBody, pc: usize, missing: &str) -> Result<u32, JsError> {
    body.code
        .get(pc + 1)
        .copied()
        .ok_or_else(|| invalid(missing))
}

#[optimize(size)]
fn verify_ext(
    body: &ChunkBody,
    word: u32,
    payload: u32,
    pc: usize,
    jumps: &mut SmallVec<[(usize, i64); 8]>,
) -> Result<(), JsError> {
    let raw = decode_a(word);
    let op = ExtOp::from_byte(raw).ok_or_else(|| {
        let mut message = String::with_capacity(48);
        message.push_str("unknown Ext sub-opcode ");
        push_u64(&mut message, u64::from(raw));
        message.push_str(" at pc ");
        push_u64(&mut message, pc as u64);
        invalid(message)
    })?;
    let arg0 = decode_bx(word);
    let max = body.max_regs;
    let b0 = (payload & 0xFF) as u8;
    let b1 = ((payload >> 8) & 0xFF) as u8;
    let b2 = ((payload >> 16) & 0xFF) as u8;
    let atom_idx = payload >> 8;
    match op {
        ExtOp::Nop | ExtOp::Debugger | ExtOp::InitFields => {}
        ExtOp::ScopeThis
        | ExtOp::Throw
        | ExtOp::CheckTdz
        | ExtOp::CheckObject
        | ExtOp::CreatePrivateKey => check_reg(arg0 as u8, max)?,
        ExtOp::PushScope => {
            check_reg(arg0 as u8, max)?;
            if b0 != 0xFF {
                check_reg(b0, max)?;
            }
            if b1 != SCOPE_FROM_CLOSURE {
                check_reg(b1, max)?;
            }
        }
        ExtOp::FindScope | ExtOp::VariableScope => {
            check_reg(arg0 as u8, max)?;
            let source = (arg0 >> 8) as u8;
            if source != SCOPE_FROM_CLOSURE {
                check_reg(source, max)?;
            }
            check_index(payload & 0xFFFF, body.atoms().len(), "atom")?;
            let skip = (payload >> 24) as i64;
            if op == ExtOp::FindScope && skip != 0 {
                jumps.push((pc, (pc as i64) + 2 + skip));
            }
        }
        ExtOp::ScopeGet | ExtOp::ScopeDelete | ExtOp::ScopeSet => {
            check_reg2(arg0 as u8, (arg0 >> 8) as u8, max)?;
            check_index(payload & 0xFFFF, body.atoms().len(), "atom")?;
        }
        ExtOp::GlobalDelete
        | ExtOp::TypeOfGlobal
        | ExtOp::SetGlobalIc
        | ExtOp::DeclareGlobalVar
        | ExtOp::DeclareGlobalLex => {
            if matches!(
                op,
                ExtOp::GlobalDelete | ExtOp::TypeOfGlobal | ExtOp::SetGlobalIc
            ) {
                check_reg(arg0 as u8, max)?;
            }
            check_index(payload & 0xFFFF, body.atoms().len(), "atom")?;
        }
        ExtOp::Pow
        | ExtOp::Eq
        | ExtOp::NotEq
        | ExtOp::StrictNotEq
        | ExtOp::Gt
        | ExtOp::Ge
        | ExtOp::In
        | ExtOp::InstanceOf => check_reg3(arg0 as u8, b0, b1, max)?,
        ExtOp::MulMod => {
            check_reg3(arg0 as u8, b0, b1, max)?;
            check_reg(b2, max)?;
            if (payload >> 24) as u8 > 1 {
                return Err(invalid("MulMod flags out of range"));
            }
        }
        ExtOp::SealTail => {}
        ExtOp::AppendLocal => {
            if arg0 >= 256 || payload >= 256 {
                return Err(invalid("AppendLocal operand out of range"));
            }
            check_reg(arg0 as u8, max)?;
            check_reg(b0, max)?;
        }
        ExtOp::BitNot
        | ExtOp::Pos
        | ExtOp::TypeOf
        | ExtOp::ToObject
        | ExtOp::ToPropertyKey
        | ExtOp::ToAddPrim
        | ExtOp::SetHomeObject
        | ExtOp::GetIter
        | ExtOp::IterClose => check_reg2(arg0 as u8, b0, max)?,
        ExtOp::ForInStart => {
            check_reg(b0, max)?;
            if u16::from(arg0 as u8) + 3 >= max {
                return Err(invalid("for-in registers out of range"));
            }
        }
        ExtOp::Await => check_reg3(arg0 as u8, b0, b1.saturating_sub(1), max)?,
        ExtOp::Yield | ExtOp::YieldStar => {
            check_reg2(arg0 as u8, b0, max)?;
            if arg0 & YIELD_RETURN_PATH != 0
                && (pc + 3 >= body.code.len() || decode_op(body.code[pc + 2]) != Opcode::Jmp)
            {
                return Err(invalid("missing generator return path"));
            }
        }
        ExtOp::DeleteProp | ExtOp::GetSuperProp => {
            check_reg2(arg0 as u8, b0, max)?;
            check_index(atom_idx, body.atoms().len(), "atom")?;
        }
        ExtOp::HasPrivateKey if (payload >> 24) as u8 == HAS_THROUGH_CACHE => {
            check_reg2(arg0 as u8, b0, max)?;
            check_index(u32::from(b1), body.ic_count(), "ic")?;
        }
        ExtOp::GetPrivateKey | ExtOp::HasPrivateKey => check_reg3(arg0 as u8, b0, b1, max)?,
        ExtOp::SetPrivateKey | ExtOp::DefinePrivateKey => check_reg3(b0, b1, b2, max)?,
        ExtOp::GetSuperElem
        | ExtOp::SetSuperElem
        | ExtOp::DeleteElem
        | ExtOp::SetProto
        | ExtOp::DefineComputedProp => {
            check_reg3(arg0 as u8, b0, b1, max)?;
            if matches!(
                op,
                ExtOp::GetSuperElem | ExtOp::SetSuperElem | ExtOp::DefineComputedProp
            ) {
                check_reg(b2, max)?;
            }
        }
        ExtOp::CopyDataProps => {
            check_reg3(arg0 as u8, b0, b1, max)?;
            let mode = (arg0 >> 8) as u8;
            if mode > 5 || (mode != 0 && b1 != 0) {
                return Err(invalid("invalid CopyDataProps mode"));
            }
        }
        ExtOp::NewClosure => {
            check_reg(arg0 as u8, max)?;
            check_index(payload & 0xFFFF, body.child_chunks().len(), "child chunk")?;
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
        ExtOp::NewConstArray => {
            check_reg(arg0 as u8, max)?;
            check_index(payload, body.const_arrays().len(), "const array")?;
        }
        ExtOp::NewRegExp => {
            let dst = arg0 as u8;
            match (arg0 >> 8) as u8 {
                0 => check_reg(dst, max)?,
                REGEXP_REPLACE_LIT => check_window(dst, 4, max)?,
                REGEXP_TEST_LIT => check_window(dst, 3, max)?,
                _ => return Err(invalid("invalid NewRegExp mode")),
            }
            check_index(payload & 0xFFFF, body.consts.len(), "const")?;
        }
        ExtOp::LoadConstWide => {
            if arg0 >= 256 {
                return Err(invalid("wide const operand out of range"));
            }
            check_reg(arg0 as u8, max)?;
            check_index(payload, body.consts.len(), "const")?;
        }
        ExtOp::NewRegExpRegs => check_reg2(arg0 as u8, (arg0 >> 8) as u8, max)?,
        ExtOp::CloseUpvals => {
            check_reg(arg0 as u8, max)?;
            let wide = u32::from(WIDE_SLOT_BASE)..=u32::from(u16::MAX);
            if payload != 0 && !wide.contains(&payload) {
                return Err(invalid("CloseUpvals wide start out of range"));
            }
        }
        ExtOp::IterNext => {
            check_reg2((arg0 & 0xFF) as u8, (arg0 >> 8) as u8, max)?;
            let delta = sign_extend_24(payload);
            jumps.push((pc, (pc as i64) + 2 + delta));
        }
        ExtOp::ForInNext => {
            check_reg(arg0 as u8, max)?;
            if (arg0 >> 8) + 3 >= max {
                return Err(invalid("for-in registers out of range"));
            }
            let delta = sign_extend_24(payload);
            jumps.push((pc, (pc as i64) + 2 + delta));
        }
        ExtOp::IterOpen
        | ExtOp::IterStep
        | ExtOp::IterSkipClose
        | ExtOp::AsyncIterOpen
        | ExtOp::AsyncIterStep => {
            check_reg(arg0 as u8, max)?;
            if (arg0 >> 8) + 2 >= max {
                return Err(invalid("iterator registers out of range"));
            }
            jumps.push((pc, (pc as i64) + 2 + sign_extend_24(payload)));
            if op == ExtOp::IterStep && (payload & ITER_STEP_SKIP_DONE) != 0 {
                jumps.push((pc, (pc as i64) + 2 + sign_extend_24(payload) + 1));
            }
        }
        ExtOp::UnpackArray => {
            check_reg(arg0 as u8, max)?;
            let count = (payload >> 24) as u8;
            if count == 0 {
                return Err(invalid("empty UnpackArray"));
            }
            check_window((arg0 >> 8) as u8, u16::from(count), max)?;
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
            check_index(payload >> 16, body.atoms().len(), "atom")?;
        }
        ExtOp::SuperConstruct
        | ExtOp::DynamicImport
        | ExtOp::CallSpread
        | ExtOp::ConstructSpread => {
            check_reg2(arg0 as u8, (payload >> 24) as u8, max)?;
            let is_spread = matches!(op, ExtOp::CallSpread | ExtOp::ConstructSpread);
            if is_spread && b2 == SPREAD_REST_MODE {
                check_reg((arg0 >> 8) as u8, max)?;
            }
            let extra = u16::from(is_spread && b2 == SPREAD_TAIL_MODE);
            check_window(b0, u16::from(b1) + extra, max)?;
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
            check_index(payload & 0xFFFF, body.child_chunks().len(), "child chunk")?;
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
        ExtOp::RestParams | ExtOp::TemplateConcat | ExtOp::AddJoin => {
            check_reg(arg0 as u8, max)?;
            if matches!(op, ExtOp::TemplateConcat | ExtOp::AddJoin) {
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
                let mut message = String::with_capacity(64);
                message.push_str("wide local slot ");
                push_u64(&mut message, u64::from(payload));
                message.push_str(" out of bounds (max_regs=");
                push_u64(&mut message, u64::from(max));
                message.push(')');
                return Err(invalid(message));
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

#[optimize(size)]
pub(crate) fn sign_extend_24(value: u32) -> i64 {
    let raw = (value & 0x00FF_FFFF) as i32;
    i64::from((raw << 8) >> 8)
}

/// Returns the target word of a jump instruction, or None when it does not jump.
#[optimize(size)]
pub(crate) fn jump_target(code: &[u32], pc: usize, word: u32) -> Option<i64> {
    let offset = match decode_op(word) {
        Opcode::Jmp => 1 + i64::from(decode_sjx(word)),
        Opcode::JmpIfFalse | Opcode::JmpIfTrue => 1 + i64::from(decode_sbx(word)),
        Opcode::LtJmpFalse | Opcode::LeJmpFalse | Opcode::EqJmpFalse => {
            1 + i64::from(decode_imm8(word))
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
            let payload = code.get(pc + 1).copied().unwrap_or(0);
            2 + sign_extend_24(payload)
        }
        Opcode::StepLtJmp => i64::from(decode_imm8(word)),
        Opcode::Ext if decode_a(word) == ExtOp::FindScope as u8 => {
            let skip = (code.get(pc + 1).copied().unwrap_or(0) >> 24) as i64;
            if skip == 0 {
                return None;
            }
            2 + skip
        }
        Opcode::Ext if ext_jumps(decode_a(word)) => {
            let payload = code.get(pc + 1).copied().unwrap_or(0);
            2 + sign_extend_24(payload)
        }
        _ => return None,
    };
    Some(pc as i64 + offset)
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn verify_instruction_slow(
    body: &ChunkBody,
    pc: usize,
    word: u32,
    jumps: &mut SmallVec<[(usize, i64); 8]>,
) -> Result<usize, JsError> {
    let op = decode_op(word);
    let max = body.max_regs;
    let a = decode_a(word);
    let b = decode_b(word);
    let c = decode_c(word);
    match op {
        Opcode::BinaryConst => {
            let payload = second_word(body, pc, "truncated BinaryConst instruction")?;
            check_reg2(a, b, max)?;
            if BinaryConstOp::from_u8(c & !BINARY_CONST_LEFT).is_none() {
                return Err(invalid("invalid BinaryConst sub-opcode"));
            }
            check_index(payload, body.consts.len(), "const")?;
            return Ok(pc + 2);
        }
        // Stored code can come from a build that has this instruction. The interpreter loop would
        // end there without an error.
        Opcode::GetElemAt | Opcode::SetElemAt | Opcode::AddWrap => {
            if op == Opcode::AddWrap && !tuning::WRAPPED_SUMS {
                return Err(invalid("wrapped sums are switched off"));
            }
            second_word(body, pc, "truncated instruction with a computed operand")?;
            check_reg3(a, b, c, max)?;
            return Ok(pc + 2);
        }
        Opcode::SetGlobalSlot => {
            let name = second_word(body, pc, "truncated SetGlobalSlot instruction")?;
            check_reg(a, max)?;
            check_index(name & 0xFFFF, body.atoms().len(), "atom")?;
            return Ok(pc + 2);
        }
        Opcode::ApplyArguments => {
            check_window(a, 4, max)?;
            check_reg(b, max)?;
        }
        Opcode::NewObject => {
            check_reg(a, max)?;
            if decode_bx(word) >> 13 > 4 {
                return Err(invalid("invalid NewObject slab class"));
            }
        }
        Opcode::LtJmpFalseImm | Opcode::LeJmpFalseImm | Opcode::EqJmpFalseImm => {
            let payload = second_word(body, pc, "truncated fused immediate compare")?;
            check_reg(a, max)?;
            jumps.push((pc, (pc as i64) + 2 + sign_extend_24(payload)));
            return Ok(pc + 2);
        }
        Opcode::CmpJmp | Opcode::CmpImmJmp | Opcode::CmpPrimJmp | Opcode::CmpConstJmp => {
            let payload = second_word(body, pc, "truncated compare-and-jump instruction")?;
            check_reg(a, max)?;
            let valid = if op == Opcode::CmpConstJmp {
                let index = usize::from(decode_bx(word));
                check_index(u32::from(decode_bx(word)), body.consts.len(), "const")?;
                // The interpreter adds the distance as it is, so it cannot be negative.
                // Nothing else fits into the word besides the wanted result.
                payload & !JUMP_WHEN_TRUE < 1 << 23 && is_strict_key(body.consts[index])
            } else {
                if op == Opcode::CmpJmp {
                    check_reg(b, max)?;
                }
                let prim = matches!(
                    decode_bx(word),
                    0..=3 | PRIM_NULLISH | PRIM_STRICT_NULLISH | PRIM_TYPE..=PRIM_TYPE_LAST
                );
                let test = CompareTest::from_payload(payload);
                test.is_some_and(|kind| kind != CompareTest::SameType || op == Opcode::CmpJmp)
                    && (op != Opcode::CmpPrimJmp || prim)
            };
            if !valid {
                return Err(invalid("invalid comparison"));
            }
            jumps.push((pc, (pc as i64) + 2 + sign_extend_24(payload)));
            return Ok(pc + 2);
        }
        Opcode::Switch => {
            check_reg(a, max)?;
            verify_switch(body, pc, usize::from(decode_bx(word)) + 1, jumps)?;
            return Ok(pc + 2);
        }
        Opcode::LoadPrims => {
            check_window(a, u16::from(b), max)?;
            if c != PrimKind::Undefined as u8 && c != PrimKind::Empty as u8 {
                return Err(invalid("invalid PrimKind immediate"));
            }
        }
        Opcode::AddIntImmJmp | Opcode::UpdateNumericJmp => {
            let payload = second_word(body, pc, "truncated AddIntImmJmp instruction")?;
            check_reg2(a, b, max)?;
            jumps.push((pc, (pc as i64) + 2 + sign_extend_24(payload)));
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
            second_word(body, pc, "truncated CompileLazy instruction")?;
            return Ok(pc + 2);
        }
        Opcode::Invalid => return Err(invalid("invalid opcode")),
        Opcode::Ext => {
            let payload = second_word(body, pc, "truncated Ext instruction")?;
            verify_ext(body, word, payload, pc, jumps)?;
            return Ok(pc + 2);
        }
        _ => return Ok(pc + 1),
    }
    Ok(pc + 1)
}

/// The interpreter reads one of the constants and then one of the jumps without another check.
/// The jumps are ordinary instructions, whose targets are checked like those of all others.
#[optimize(size)]
fn switch_table_error(pc: usize) -> JsError {
    let mut message = String::with_capacity(40);
    message.push_str("invalid switch table at pc ");
    push_u64(&mut message, pc as u64);
    invalid(message)
}

#[optimize(size)]
fn verify_switch(
    body: &ChunkBody,
    pc: usize,
    slots: usize,
    jumps_list: &mut SmallVec<[(usize, i64); 8]>,
) -> Result<(), JsError> {
    let first = body.code.get(pc + 1).copied();
    let is_typeof = first == Some(TYPEOF_SWITCH_TABLE);
    let table_end = pc + 2 + slots + usize::from(!is_typeof);
    let Some(table) = body.code.get(pc + 2..table_end) else {
        return Err(switch_table_error(pc));
    };
    let jumps_ok = table.iter().all(|&word| decode_op(word) == Opcode::Jmp);
    let valid = if is_typeof {
        slots == 8 && jumps_ok
    } else {
        let cases = first.and_then(|start| {
            let start = start as usize;
            body.consts.get(start..start.checked_add(slots)?)
        });
        slots.is_power_of_two()
            && cases.is_some_and(|cases| cases.iter().all(|&case| is_strict_key(case)))
            && jumps_ok
    };
    if !valid {
        return Err(switch_table_error(pc));
    }
    for (offset, &word) in table.iter().enumerate() {
        let jump_pc = pc + 2 + offset;
        let target = (jump_pc as i64) + 1 + i64::from(decode_sjx(word));
        if target < 0 {
            let mut message = String::with_capacity(64);
            message.push_str("switch jump at pc ");
            push_u64(&mut message, jump_pc as u64);
            message.push_str(" targets ");
            message.push('-');
            push_u64(&mut message, target.unsigned_abs());
            return Err(invalid(message));
        }
        jumps_list.push((jump_pc, target));
    }
    Ok(())
}

/// The interpreter takes equal bits for equal values, which is wrong for NaN. It also does not
/// compare the integer 0 with a constant that has other bits, although -0 would be equal to it.
#[optimize(size)]
fn is_strict_key(constant: Value) -> bool {
    strict_key(constant) == Some(constant)
}

/// Verifies one compiled chunk's registers, indices, jumps, and handler ranges.
pub fn verify_chunk(body: &ChunkBody) -> Result<(), CoreError> {
    verify_chunk_checked(body, true).map_err(JsError::into_inner)
}

pub(crate) fn verify_chunk_inner(body: &ChunkBody) -> Result<(), JsError> {
    verify_chunk_checked(body, false)
}

#[inline(never)]
fn verify_chunk_checked(body: &ChunkBody, check_spans: bool) -> Result<(), JsError> {
    if body.max_regs == 0 {
        let mut message = String::with_capacity(48);
        message.push_str("invalid max_regs ");
        push_u64(&mut message, u64::from(body.max_regs));
        message.push_str(" (expected 1..=65535)");
        return Err(invalid(message));
    }
    if !body.spans.is_empty() && body.spans.len() != body.code.len() {
        return Err(invalid("span table length does not match code length"));
    }
    if check_spans {
        body.spans
            .verify_indexed(body.span_index())
            .map_err(invalid)?;
    } else {
        debug_assert!(body.spans.verify_indexed(body.span_index()).is_ok());
    }
    for array in body.const_arrays() {
        if array.len() > crate::builtins::MAX_DENSE_ARRAY_LEN as usize {
            return Err(invalid("const array length out of range"));
        }
        if let crate::compiler::bytecode::ConstArray::Values(values) = array
            && values
                .iter()
                .any(|&value| !crate::compiler::bytecode::ConstArray::is_primitive_value(value))
        {
            return Err(invalid("const array contains non-primitive value"));
        }
    }
    let code = &*body.code;
    let code_len = code.len();
    let max = body.max_regs;
    let consts_len = body.consts.len();
    let ic_count = body.ic_count();
    let upvalues_len = body.upvalues.len();
    let atoms_len = body.atoms().len();
    let words = code_len.div_ceil(64) + 1;
    let mut small_bounds = [0u64; 8];
    let mut heap_bounds = Vec::new();
    let boundaries: &mut [u64] = if words <= 8 {
        &mut small_bounds[..words]
    } else {
        heap_bounds.resize(words, 0);
        &mut heap_bounds
    };
    let mut jumps: SmallVec<[(usize, i64); 8]> = SmallVec::new();
    let mut last = None;
    let mut pc = 0usize;
    while pc < code_len {
        boundaries[pc >> 6] |= 1u64 << (pc & 63);
        let word = code[pc];
        last = Some((pc, word));
        let op = decode_op(word);
        let a = decode_a(word);
        let b = decode_b(word);
        let c = decode_c(word);
        match op {
            Opcode::Mov | Opcode::Neg | Opcode::Not => {
                check_reg(a, max)?;
                if decode_bx(word) >= max {
                    return Err(invalid(if op == Opcode::Mov {
                        "copied register out of bounds"
                    } else {
                        "unary operand register out of bounds"
                    }));
                }
            }
            Opcode::KeepArguments => check_reg2(a, b, max)?,
            Opcode::LoadConst => {
                check_reg(a, max)?;
                check_index(u32::from(decode_bx(word)), consts_len, "const")?;
            }
            Opcode::LoadSmi | Opcode::GetGlobalSlot => check_reg(a, max)?,
            Opcode::Return => {
                check_reg(a, max)?;
                if c == RETURN_ITER_RESULT {
                    check_reg(b, max)?;
                } else if decode_bx(word) > RETURN_UNDEFINED {
                    return Err(invalid("invalid Return operand"));
                }
            }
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
            | Opcode::Le
            | Opcode::GetElem
            | Opcode::GetElemRef
            | Opcode::SetElem => check_reg3(a, b, c, max)?,
            Opcode::AddIntImm
            | Opcode::UpdateNumeric
            | Opcode::BitAndImm
            | Opcode::BitOrImm
            | Opcode::BitXorImm
            | Opcode::ShlImm
            | Opcode::ShrImm
            | Opcode::UshrImm
            | Opcode::MulImm => check_reg2(a, b, max)?,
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
                check_index(u32::from(c), ic_count, "ic")?;
            }
            Opcode::GetGlobalIc => {
                check_reg(a, max)?;
                check_index(u32::from(decode_bx(word)), atoms_len, "atom")?;
            }
            Opcode::GetUpval | Opcode::SetUpval => {
                check_reg(a, max)?;
                check_index(u32::from(decode_bx(word)), upvalues_len, "upvalue")?;
            }
            Opcode::Call | Opcode::CallMethodIc => {
                check_window(a, u16::from(b) + 2, max)?;
                if op == Opcode::CallMethodIc {
                    check_index(u32::from(c), ic_count, "ic")?;
                }
            }
            Opcode::Construct => check_window(a, u16::from(b) + 1, max)?,
            _ => {
                pc = verify_instruction_slow(body, pc, word, &mut jumps)?;
                continue;
            }
        }
        pc += 1;
    }
    if pc != code_len {
        return Err(invalid("instruction extends past end of code"));
    }
    let ends_safely = last.is_some_and(|(last_pc, word)| match decode_op(word) {
        Opcode::Return => last_pc + 1 == code_len,
        Opcode::Ext => last_pc + 2 == code_len && decode_a(word) == ExtOp::Throw as u8,
        _ => false,
    });
    if !ends_safely {
        return Err(invalid("code does not end with a return or throw"));
    }
    boundaries[code_len >> 6] |= 1u64 << (code_len & 63);
    let is_boundary = |pc: usize| boundaries[pc >> 6] & (1u64 << (pc & 63)) != 0;
    let body_start = body.body_start() as usize;
    if body_start >= code_len || !is_boundary(body_start) {
        let mut message = String::with_capacity(40);
        message.push_str("invalid body start ");
        push_u64(&mut message, body_start as u64);
        return Err(invalid(message));
    }
    for (pc, target) in jumps {
        if target < 0 || target >= code_len as i64 {
            let mut message = String::with_capacity(48);
            message.push_str("jump at pc ");
            push_u64(&mut message, pc as u64);
            message.push_str(" targets ");
            if target < 0 {
                message.push('-');
            }
            push_u64(&mut message, target.unsigned_abs());
            message.push_str(" outside code");
            return Err(invalid(message));
        }
        if !is_boundary(target as usize) {
            let mut message = String::with_capacity(64);
            message.push_str("jump at pc ");
            push_u64(&mut message, pc as u64);
            message.push_str(" targets non-instruction boundary ");
            if target < 0 {
                message.push('-');
            }
            push_u64(&mut message, target.unsigned_abs());
            return Err(invalid(message));
        }
    }
    for (index, handler) in body.handlers().iter().enumerate() {
        let start = handler.try_start as usize;
        let end = handler.try_end as usize;
        let handler_pc = handler.handler_pc as usize;
        if start > end || end > code_len {
            let mut message = String::with_capacity(48);
            message.push_str("exception handler ");
            push_u64(&mut message, index as u64);
            message.push_str(" range out of bounds");
            return Err(invalid(message));
        }
        if !is_boundary(start) || !is_boundary(end) {
            let mut message = String::with_capacity(64);
            message.push_str("exception handler ");
            push_u64(&mut message, index as u64);
            message.push_str(" range not on instruction boundary");
            return Err(invalid(message));
        }
        if handler_pc >= code_len || !is_boundary(handler_pc) {
            let mut message = String::with_capacity(48);
            message.push_str("exception handler ");
            push_u64(&mut message, index as u64);
            message.push_str(" handler_pc invalid");
            return Err(invalid(message));
        }
        check_reg(handler.catch_reg, max)?;
    }
    if !body.ics.is_empty() && !body.ic_atoms.is_empty() {
        return Err(invalid("chunk has both cold and warm inline caches"));
    }
    if ic_count > 256 {
        return Err(invalid("inline cache table exceeds 8-bit index limit"));
    }
    for &atom in &body.ic_atoms {
        if atom.is_symbol()
            && let Some(place) = InlineCache::new(atom).private_place()
        {
            check_index(place & 0xFFFF, upvalues_len, "upvalue")?;
        }
    }
    for ic in &body.ics {
        if ic.kind() == IcKind::Polymorphic {
            check_index(ic.slot_or_pic(), body.pics.len(), "pic")?;
        }
        if let Some(place) = ic.private_place() {
            check_index(place & 0xFFFF, upvalues_len, "upvalue")?;
        }
    }
    for pic in &body.pics {
        let mut empty = false;
        for &shape_aux in &pic.shape_aux {
            if shape_aux == PicEntry::EMPTY_SHAPE_AUX {
                empty = true;
            } else if empty {
                return Err(invalid("pic entry after empty sentinel"));
            }
        }
    }
    Ok(())
}
