// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Bytecode verifier.

use smallvec::SmallVec;

use crate::compiler::bytecode::decode::sign_extend_24;
use crate::compiler::bytecode::{
    HAS_THROUGH_CACHE, IcKind, ITER_STEP_SKIP_DONE, InlineCache, JUMP_WHEN_TRUE, NO_FAST_REG,
    Opcode, PRIM_NULLISH, PRIM_STRICT_NULLISH, PRIM_TYPE, PRIM_TYPE_LAST, PrimKind,
    REGEXP_REPLACE_LIT, REGEXP_TEST_LIT, RETURN_ITER_RESULT, RETURN_UNDEFINED, SCOPE_FROM_CLOSURE,
    SPREAD_REST_MODE, SPREAD_TAIL_MODE, WIDE_SLOT_BASE, YIELD_RETURN_PATH, decode_a, decode_b,
    decode_bx, decode_c, decode_imm8, decode_op, decode_sbx, decode_sjx,
};
use crate::error::{ErrorKind, JsError as CoreError, push_u64};
use crate::parser::PError as JsError;

#[optimize(size)]
fn invalid(message: impl Into<String>) -> JsError {
    JsError::new(ErrorKind::InternalError, message)
}
fn check_reg(reg: u8, max_regs: u16) -> Result<(), JsError> {
    if u16::from(reg) < max_regs {
        return Ok(());
    }
    Err(reg_oob_error(&[reg], max_regs))
}
fn check_reg2(a: u8, b: u8, max_regs: u16) -> Result<(), JsError> {
        return Ok(());
    }
    Err(reg_oob_error(&[a, b], max_regs))
}
fn check_reg3(a: u8, b: u8, c: u8, max_regs: u16) -> Result<(), JsError> {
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
        ExtOp::FindScope | ExtOp::VariableScope => {
            check_reg(arg0 as u8, max)?;
            let source = (arg0 >> 8) as u8;
            if source != SCOPE_FROM_CLOSURE {
                check_reg(source, max)?;
            }
        }
        ExtOp::ScopeGet | ExtOp::ScopeDelete | ExtOp::ScopeSet => {
            check_reg2(arg0 as u8, (arg0 >> 8) as u8, max)?;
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
        }
        ExtOp::Pow
        | ExtOp::Eq
        | ExtOp::NotEq
        | ExtOp::StrictNotEq
        | ExtOp::Gt
        | ExtOp::Ge
        | ExtOp::In
        | ExtOp::InstanceOf => check_reg3(arg0 as u8, b0, b1, max)?,
        ExtOp::BitNot
        | ExtOp::Pos
        | ExtOp::TypeOf
        | ExtOp::ToObject
        | ExtOp::ToPropertyKey
        | ExtOp::SetHomeObject => check_reg2(arg0 as u8, b0, max)?,
        ExtOp::Await => check_reg3(arg0 as u8, b0, b1.saturating_sub(1), max)?,
            check_reg2(arg0 as u8, b0, max)?;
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
        ExtOp::NewClosure => {
            check_reg(arg0 as u8, max)?;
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
            check_index(payload & 0xFFFF, body.consts.len(), "const")?;
        }
        ExtOp::LoadConstWide => {
            if arg0 >= 256 {
                return Err(invalid("wide const operand out of range"));
            }
            check_reg(arg0 as u8, max)?;
            check_index(payload, body.consts.len(), "const")?;
        }
            if arg0 == u16::from(NO_FAST_REG) {
                if payload == 0 {
                    return Err(invalid("CloseUpvals no-fast sentinel needs a wide start"));
                }
            } else {
                let reg =
                    u8::try_from(arg0).map_err(|_| invalid("CloseUpvals register out of range"))?;
                check_reg(reg, max)?;
            }
            let wide_range = u32::from(WIDE_SLOT_BASE)..=u32::from(u16::MAX);
            if payload != 0 && !wide_range.contains(&payload) {
        ExtOp::DefineDataProp | ExtOp::DefineGetter | ExtOp::DefineSetter => {
            check_reg2(b0, b1, max)?;
        }
        ExtOp::SuperConstruct
        | ExtOp::DynamicImport
        | ExtOp::CallSpread
        | ExtOp::ConstructSpread => {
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
            check_reg(arg0 as u8, max)?;
            let heritage = payload >> 16;
            if heritage != 0xFFFF {
                check_reg(heritage as u8, max)?;
            }
        }
            check_reg(arg0 as u8, max)?;
        }
            check_reg(arg0 as u8, max)?;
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
    body: &ChunkBody,
    pc: usize,
    jumps: &mut SmallVec<[(usize, i64); 8]>,
) -> Result<usize, JsError> {
    let op = decode_op(word);
    let max = body.max_regs;
    let a = decode_a(word);
    let b = decode_b(word);
    let c = decode_c(word);
    match op {
            if op == Opcode::AddWrap && !tuning::WRAPPED_SUMS {
                return Err(invalid("wrapped sums are switched off"));
            second_word(body, pc, "truncated instruction with a computed operand")?;
            let name = second_word(body, pc, "truncated SetGlobalSlot instruction")?;
        Opcode::LtJmpFalseImm | Opcode::LeJmpFalseImm | Opcode::EqJmpFalseImm => {
            let payload = second_word(body, pc, "truncated fused immediate compare")?;
            check_reg(a, max)?;
        Opcode::CmpJmp | Opcode::CmpImmJmp | Opcode::CmpPrimJmp | Opcode::CmpConstJmp => {
            let payload = second_word(body, pc, "truncated compare-and-jump instruction")?;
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
            };
            if !valid {
            verify_switch(body, pc, usize::from(decode_bx(word)) + 1, jumps)?;
            let payload = second_word(body, pc, "truncated AddIntImmJmp instruction")?;
            check_reg2(a, b, max)?;
            jumps.push((pc, (pc as i64) + 2 + sign_extend_24(payload)));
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
    }
    Ok(pc + 1)
}

/// Verifies one compiled chunk's registers, indices, jumps, and handler ranges.
pub fn verify_chunk(body: &ChunkBody) -> Result<(), CoreError> {
}

#[inline(never)]
#[optimize(size)]
    let mut pc = 0usize;
    }
        return Err(invalid("instruction extends past end of code"));
    }
/// The jump targets that verification records, for tests that compare them with `decode`.
#[cfg(test)]
pub(crate) fn verify_recorded_jumps(body: &ChunkBody) -> Result<Vec<(usize, i64)>, JsError> {
    let mut jumps = SmallVec::new();
    verify_instructions(body, &mut jumps, |_| {})?;
    Ok(jumps.to_vec())
}

        let mut message = String::with_capacity(40);
        message.push_str("invalid body start ");
        push_u64(&mut message, body_start as u64);
        return Err(invalid(message));
    }
        }
        if !is_boundary(target as usize) {
        }
    }
        let start = handler.try_start as usize;
        let end = handler.try_end as usize;
        let handler_pc = handler.handler_pc as usize;
        }
        if !is_boundary(start) || !is_boundary(end) {
        }
        }
    }
        if ic.kind() == IcKind::Polymorphic {
        }
    }
    for pic in &body.pics {
    }
    Ok(())
}
