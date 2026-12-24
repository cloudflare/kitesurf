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
    entry::ends_safely_code,
};
use crate::compiler::case_table::strict_key;
use crate::error::{ErrorKind, JsError as CoreError, push_u64};
use crate::parser::PError as JsError;
use crate::tuning;
use crate::value::Value;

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
fn fuse_op(word: u32, next: u32) -> Option<Opcode> {
    let fused = match decode_op(word) {
        Opcode::AddIntImm => Opcode::AddIntImmJmp,
        Opcode::UpdateNumeric => Opcode::UpdateNumericJmp,
        _ => return None,
    };
    (decode_op(next) == Opcode::Jmp).then_some(fused)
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
        )
    )
}

#[optimize(size)]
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

#[optimize(size)]
pub(crate) fn fuse_superinstructions(body: &mut ChunkBody, targets: &mut Vec<bool>) {
    let len = body.code.len();
    if len < 2 {
        return;
    }
    let mut scan = 0usize;
    let mut candidate = false;
    while scan + 1 < len {
        let word = body.code[scan];
        if fuse_op(word, body.code[scan + 1]).is_some() {
            candidate = true;
            break;
        }
        scan += instruction_words(word);
    }
    if !candidate {
        return;
    }
    targets.clear();
    targets.resize(len + 1, false);
    let mut pc = 0usize;
    while pc < len {
        let word = body.code[pc];
        let target = jump_target(&body.code, pc, word);
        if let Some(target) = target
            && target >= 0
            && (target as usize) <= len
        {
            targets[target as usize] = true;
        }
        pc += instruction_words(word);
    }
    for handler in &body.handlers {
        for boundary in [
            handler.try_start as usize,
            handler.try_end as usize,
            handler.handler_pc as usize,
        ] {
            if boundary <= len {
                targets[boundary] = true;
            }
        }
    }
    // The code before this runs on its own, so an instruction cannot reach across.
    if (body.body_start as usize) <= len {
        targets[body.body_start as usize] = true;
    }
    let mut pc = 0usize;
    while pc + 1 < len {
        let word = body.code[pc];
        if let Some(fused) = fuse_op(word, body.code[pc + 1])
            && !targets[pc + 1]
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
            body.code[pc] = (word & !0xFF) | fused as u32;
            body.code[pc + 1] >>= 8;
            pc += 2;
            continue;
        }
        pc += instruction_words(word);
    }
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn invalid(message: impl Into<String>) -> JsError {
    JsError::new(ErrorKind::InternalError, message)
}

/// Hoisted invariant bounds of the chunk being verified.
#[derive(Clone, Copy)]
struct VerifyLimits<'a> {
    max_regs: u16,
    consts: &'a [Value],
    atoms: usize,
    ics: usize,
    upvalues: usize,
    children: usize,
}

#[inline]
fn check_reg(reg: u8, max_regs: u16) -> Result<(), JsError> {
    if u16::from(reg) < max_regs {
        return Ok(());
    }
    Err(reg_oob_error(&[reg], max_regs))
}

#[inline]
fn check_reg2(a: u8, b: u8, max_regs: u16) -> Result<(), JsError> {
    if u16::from(a) < max_regs && u16::from(b) < max_regs {
        return Ok(());
    }
    Err(reg_oob_error(&[a, b], max_regs))
}

#[inline]
fn check_reg3(a: u8, b: u8, c: u8, max_regs: u16) -> Result<(), JsError> {
    if u16::from(a) < max_regs && u16::from(b) < max_regs && u16::from(c) < max_regs {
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

#[inline]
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
fn second_word(code: &[u32], pc: usize, missing: &str) -> Result<u32, JsError> {
    code.get(pc + 1).copied().ok_or_else(|| invalid(missing))
}

#[inline(never)]
fn verify_ext(
    code: &[u32],
    limits: VerifyLimits<'_>,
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
    let max = limits.max_regs;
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
            check_index(payload & 0xFFFF, limits.atoms, "atom")?;
            let skip = (payload >> 24) as i64;
            if op == ExtOp::FindScope && skip != 0 {
                jumps.push((pc, (pc as i64) + 2 + skip));
            }
        }
        ExtOp::ScopeGet | ExtOp::ScopeDelete | ExtOp::ScopeSet => {
            check_reg2(arg0 as u8, (arg0 >> 8) as u8, max)?;
            check_index(payload & 0xFFFF, limits.atoms, "atom")?;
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
            check_index(payload & 0xFFFF, limits.atoms, "atom")?;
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
        | ExtOp::ToAddPrim
        | ExtOp::SetHomeObject
        | ExtOp::GetIter
        | ExtOp::ForInStart
        | ExtOp::IterClose => check_reg2(arg0 as u8, b0, max)?,
        ExtOp::Await => check_reg3(arg0 as u8, b0, b1.saturating_sub(1), max)?,
        ExtOp::Yield | ExtOp::YieldStar => {
            check_reg2(arg0 as u8, b0, max)?;
            if arg0 & YIELD_RETURN_PATH != 0
                && (pc + 3 >= code.len() || decode_op(code[pc + 2]) != Opcode::Jmp)
            {
                return Err(invalid("missing generator return path"));
            }
        }
        ExtOp::DeleteProp | ExtOp::GetSuperProp => {
            check_reg2(arg0 as u8, b0, max)?;
            check_index(atom_idx, limits.atoms, "atom")?;
        }
        ExtOp::HasPrivateKey if (payload >> 24) as u8 == HAS_THROUGH_CACHE => {
            check_reg2(arg0 as u8, b0, max)?;
            check_index(u32::from(b1), limits.ics, "ic")?;
        }
        ExtOp::GetPrivateKey | ExtOp::HasPrivateKey => check_reg3(arg0 as u8, b0, b1, max)?,
        ExtOp::SetPrivateKey | ExtOp::DefinePrivateKey => check_reg3(b0, b1, b2, max)?,
        ExtOp::GetSuperElem
        | ExtOp::SetSuperElem
        | ExtOp::DeleteElem
        | ExtOp::SetProto
        | ExtOp::CopyDataProps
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
            check_index(payload & 0xFFFF, limits.children, "child chunk")?;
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
            check_index(payload & 0xFFFF, limits.consts.len(), "const")?;
            check_index(payload >> 16, limits.consts.len(), "const")?;
        }
        ExtOp::LoadConstWide => {
            if arg0 >= 256 {
                return Err(invalid("wide const operand out of range"));
            }
            check_reg(arg0 as u8, max)?;
            check_index(payload, limits.consts.len(), "const")?;
        }
        ExtOp::NewRegExpRegs => check_reg3(arg0 as u8, (arg0 >> 8) as u8, b0, max)?,
        ExtOp::CloseUpvals => {
            check_reg(arg0 as u8, max)?;
            let wide = u32::from(WIDE_SLOT_BASE)..=u32::from(u16::MAX);
            if payload != 0 && !wide.contains(&payload) {
                return Err(invalid("CloseUpvals wide start out of range"));
            }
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
            check_index(payload >> 16, limits.atoms, "atom")?;
        }
        ExtOp::SuperConstruct
        | ExtOp::DynamicImport
        | ExtOp::CallSpread
        | ExtOp::ConstructSpread => {
            check_reg2(arg0 as u8, (payload >> 24) as u8, max)?;
            if matches!(op, ExtOp::CallSpread | ExtOp::ConstructSpread) && b2 == SPREAD_REST_MODE {
                check_reg((arg0 >> 8) as u8, max)?;
            }
            check_window(b0, u16::from(b1), max)?;
        }
        ExtOp::CallDirectEval => {
            check_reg(arg0 as u8, max)?;
            let source = (arg0 >> 8) as u8;
            if source != SCOPE_FROM_CLOSURE {
                check_reg(source, max)?;
            }
            check_window(arg0 as u8, u16::from(b0) + 2, max)?;
            check_index(payload >> 16, limits.consts.len(), "const")?;
        }
        ExtOp::CreateClass => {
            check_reg(arg0 as u8, max)?;
            check_index(payload & 0xFFFF, limits.children, "child chunk")?;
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
            check_index(first, limits.consts.len(), "const")?;
            let last = first as usize + 2 * ((payload >> 16) as usize);
            if last >= limits.consts.len() {
                return Err(invalid("template const range out of bounds"));
            }
        }
    }
    Ok(())
}

#[inline]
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

#[inline]
fn verify_instruction(
    code: &[u32],
    pc: usize,
    word: u32,
    limits: VerifyLimits<'_>,
    jumps: &mut SmallVec<[(usize, i64); 8]>,
) -> Result<usize, JsError> {
    let op = decode_op(word);
    let max = limits.max_regs;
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
            check_index(u32::from(decode_bx(word)), limits.consts.len(), "const")?;
        }
        Opcode::LoadSmi | Opcode::GetGlobalSlot | Opcode::Return => check_reg(a, max)?,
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
        Opcode::BinaryConst => {
            let payload = second_word(code, pc, "truncated BinaryConst instruction")?;
            check_reg2(a, b, max)?;
            if BinaryConstOp::from_u8(c & !BINARY_CONST_LEFT).is_none() {
                return Err(invalid("invalid BinaryConst sub-opcode"));
            }
            check_index(payload, limits.consts.len(), "const")?;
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
            check_index(u32::from(c), limits.ics, "ic")?;
        }
        // Stored code can come from a build that has this instruction. The interpreter loop would
        // end there without an error.
        Opcode::GetElemAt | Opcode::SetElemAt | Opcode::AddWrap => {
            if op == Opcode::AddWrap && !tuning::WRAPPED_SUMS {
                return Err(invalid("wrapped sums are switched off"));
            }
            second_word(code, pc, "truncated instruction with a computed operand")?;
            check_reg3(a, b, c, max)?;
            return Ok(pc + 2);
        }
        Opcode::GetGlobalIc => {
            check_reg(a, max)?;
            check_index(u32::from(decode_bx(word)), limits.atoms, "atom")?;
        }
        Opcode::SetGlobalSlot => {
            let name = second_word(code, pc, "truncated SetGlobalSlot instruction")?;
            check_reg(a, max)?;
            check_index(name & 0xFFFF, limits.atoms, "atom")?;
            return Ok(pc + 2);
        }
        Opcode::GetUpval | Opcode::SetUpval => {
            check_reg(a, max)?;
            check_index(u32::from(decode_bx(word)), limits.upvalues, "upvalue")?;
        }
        Opcode::Call | Opcode::CallMethodIc => {
            check_window(a, u16::from(b) + 2, max)?;
            if op == Opcode::CallMethodIc {
                check_index(u32::from(c), limits.ics, "ic")?;
            }
        }
        Opcode::Construct => check_window(a, u16::from(b) + 1, max)?,
        Opcode::ApplyArguments => {
            check_window(a, 4, max)?;
            check_reg(b, max)?;
        }
        Opcode::NewObject => {
            check_reg(a, max)?;
            if decode_bx(word) >> 14 > 3 {
                return Err(invalid("invalid NewObject slab class"));
            }
        }
        Opcode::LtJmpFalseImm | Opcode::LeJmpFalseImm | Opcode::EqJmpFalseImm => {
            let payload = second_word(code, pc, "truncated fused immediate compare")?;
            check_reg(a, max)?;
            jumps.push((pc, (pc as i64) + 2 + sign_extend_24(payload)));
            return Ok(pc + 2);
        }
        Opcode::CmpJmp | Opcode::CmpImmJmp | Opcode::CmpPrimJmp | Opcode::CmpConstJmp => {
            let payload = second_word(code, pc, "truncated compare-and-jump instruction")?;
            check_reg(a, max)?;
            let valid = if op == Opcode::CmpConstJmp {
                let bx = decode_bx(word);
                let Some(&constant) = limits.consts.get(usize::from(bx)) else {
                    return Err(index_oob_error(u32::from(bx), "const"));
                };
                // The interpreter adds the distance as it is, so it cannot be negative.
                // Nothing else fits into the word besides the wanted result.
                payload & !JUMP_WHEN_TRUE < 1 << 23 && is_strict_key(constant)
            } else {
                if op == Opcode::CmpJmp {
                    check_reg(b, max)?;
                }
                let prim = matches!(
                    decode_bx(word),
                    0..=3 | PRIM_NULLISH | PRIM_STRICT_NULLISH | PRIM_TYPE..=PRIM_TYPE_LAST
                );
                CompareTest::from_payload(payload).is_some() && (op != Opcode::CmpPrimJmp || prim)
            };
            if !valid {
                return Err(invalid("invalid comparison"));
            }
            jumps.push((pc, (pc as i64) + 2 + sign_extend_24(payload)));
            return Ok(pc + 2);
        }
        Opcode::Switch => {
            check_reg(a, max)?;
            verify_switch(
                code,
                limits.consts,
                pc,
                usize::from(decode_bx(word)) + 1,
                jumps,
            )?;
            return Ok(pc + 2);
        }
        Opcode::LoadPrims => {
            check_window(a, u16::from(b), max)?;
            if c != PrimKind::Undefined as u8 && c != PrimKind::Empty as u8 {
                return Err(invalid("invalid PrimKind immediate"));
            }
        }
        Opcode::AddIntImmJmp | Opcode::UpdateNumericJmp => {
            let payload = second_word(code, pc, "truncated AddIntImmJmp instruction")?;
            check_reg2(a, b, max)?;
            jumps.push((pc, (pc as i64) + 2 + sign_extend_24(payload)));
            return Ok(pc + 2);
        }
        Opcode::StepLtJmp => {
            if pc + 1 >= code.len() {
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
            second_word(code, pc, "truncated CompileLazy instruction")?;
            return Ok(pc + 2);
        }
        Opcode::Invalid => return Err(invalid("invalid opcode")),
        Opcode::Ext => {
            let payload = second_word(code, pc, "truncated Ext instruction")?;
            verify_ext(code, limits, word, payload, pc, jumps)?;
            return Ok(pc + 2);
        }
    }
    Ok(pc + 1)
}

/// The interpreter reads one of the constants and then one of the jumps without another check.
/// The jumps are ordinary instructions, whose targets are checked like those of all others.
#[cold]
#[inline(never)]
#[optimize(size)]
fn switch_table_error(pc: usize) -> JsError {
    let mut message = String::with_capacity(40);
    message.push_str("invalid switch table at pc ");
    push_u64(&mut message, pc as u64);
    invalid(message)
}

fn verify_switch(
    code: &[u32],
    consts: &[Value],
    pc: usize,
    slots: usize,
    jumps_list: &mut SmallVec<[(usize, i64); 8]>,
) -> Result<(), JsError> {
    let cases = code.get(pc + 1).and_then(|&first| {
        let first = first as usize;
        consts.get(first..first.checked_add(slots)?)
    });
    let table = code.get(pc + 2..pc + 3 + slots);
    let Some(table) = table else {
        return Err(switch_table_error(pc));
    };
    let valid = slots.is_power_of_two()
        && cases.is_some_and(|cases| cases.iter().all(|&case| is_strict_key(case)))
        && table.iter().all(|&word| decode_op(word) == Opcode::Jmp);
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
fn is_strict_key(constant: Value) -> bool {
    strict_key(constant) == Some(constant)
}

/// Verifies one compiled chunk's registers, indices, jumps, and handler ranges.
#[optimize(size)]
pub fn verify_chunk(body: &ChunkBody) -> Result<(), CoreError> {
    verify_chunk_inner(body).map_err(JsError::into_inner)
}

#[inline]
fn is_boundary(boundaries: &[u64], pc: usize) -> bool {
    boundaries[pc >> 6] & (1u64 << (pc & 63)) != 0
}

#[inline]
fn ends_with_safe_op(code_len: usize, last_pc: usize, word: u32) -> bool {
    match decode_op(word) {
        Opcode::Return => true,
        Opcode::Ext => last_pc + 2 == code_len && decode_a(word) == ExtOp::Throw as u8,
        _ => false,
    }
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn max_regs_error(max_regs: u16) -> JsError {
    let mut message = String::with_capacity(48);
    message.push_str("invalid max_regs ");
    push_u64(&mut message, u64::from(max_regs));
    message.push_str(" (expected 1..=65535)");
    invalid(message)
}

#[inline]
fn verify_header(body: &ChunkBody) -> Result<(), JsError> {
    if body.max_regs == 0 {
        return Err(max_regs_error(body.max_regs));
    }
    let code = &body.code;
    let last = match code.last() {
        Some(&word) => word,
        None => return Err(invalid("code does not end with a return or throw")),
    };
    // The verifier loop confirms the last instruction, so common endings skip a second scan.
    let quick_end = decode_op(last) == Opcode::Return
        || code
            .len()
            .checked_sub(2)
            .is_some_and(|index| ends_with_safe_op(code.len(), index, code[index]));
    if !quick_end && !ends_safely_code(code) {
        return Err(invalid("code does not end with a return or throw"));
    }
    if !body.spans.is_empty() && body.spans.len() != body.code.len() {
        return Err(invalid("span table length does not match code length"));
    }
    body.spans.verify().map_err(invalid)
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn body_start_error(body_start: usize) -> JsError {
    let mut message = String::with_capacity(40);
    message.push_str("invalid body start ");
    push_u64(&mut message, body_start as u64);
    invalid(message)
}

#[inline]
fn verify_body_start(body_start: usize, len: usize, boundaries: &[u64]) -> Result<(), JsError> {
    if body_start < len && is_boundary(boundaries, body_start) {
        return Ok(());
    }
    Err(body_start_error(body_start))
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn jump_oob_error(pc: usize, target: i64) -> JsError {
    let mut message = String::with_capacity(48);
    message.push_str("jump at pc ");
    push_u64(&mut message, pc as u64);
    message.push_str(" targets ");
    if target < 0 {
        message.push('-');
    }
    push_u64(&mut message, target.unsigned_abs());
    message.push_str(" outside code");
    invalid(message)
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn jump_boundary_error(pc: usize, target: i64) -> JsError {
    let mut message = String::with_capacity(64);
    message.push_str("jump at pc ");
    push_u64(&mut message, pc as u64);
    message.push_str(" targets non-instruction boundary ");
    if target < 0 {
        message.push('-');
    }
    push_u64(&mut message, target.unsigned_abs());
    invalid(message)
}

#[inline]
fn verify_jumps(jumps: &[(usize, i64)], len: usize, boundaries: &[u64]) -> Result<(), JsError> {
    for &(pc, target) in jumps {
        if target as u64 >= len as u64 {
            return Err(jump_oob_error(pc, target));
        }
        if !is_boundary(boundaries, target as usize) {
            return Err(jump_boundary_error(pc, target));
        }
    }
    Ok(())
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn handler_range_error(index: usize) -> JsError {
    let mut message = String::with_capacity(48);
    message.push_str("exception handler ");
    push_u64(&mut message, index as u64);
    message.push_str(" range out of bounds");
    invalid(message)
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn handler_boundary_error(index: usize) -> JsError {
    let mut message = String::with_capacity(64);
    message.push_str("exception handler ");
    push_u64(&mut message, index as u64);
    message.push_str(" range not on instruction boundary");
    invalid(message)
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn handler_pc_error(index: usize) -> JsError {
    let mut message = String::with_capacity(48);
    message.push_str("exception handler ");
    push_u64(&mut message, index as u64);
    message.push_str(" handler_pc invalid");
    invalid(message)
}

#[inline]
fn verify_handlers(body: &ChunkBody, boundaries: &[u64]) -> Result<(), JsError> {
    let len = body.code.len();
    for (index, handler) in body.handlers.iter().enumerate() {
        let start = handler.try_start as usize;
        let end = handler.try_end as usize;
        let handler_pc = handler.handler_pc as usize;
        if start > end || end > len {
            return Err(handler_range_error(index));
        }
        if !is_boundary(boundaries, start) || !is_boundary(boundaries, end) {
            return Err(handler_boundary_error(index));
        }
        if handler_pc >= len || !is_boundary(boundaries, handler_pc) {
            return Err(handler_pc_error(index));
        }
        check_reg(handler.catch_reg, body.max_regs)?;
    }
    Ok(())
}

#[inline]
fn verify_ic_tables(body: &ChunkBody) -> Result<(), JsError> {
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

#[inline(never)]
pub(crate) fn verify_chunk_inner(body: &ChunkBody) -> Result<(), JsError> {
    verify_header(body)?;
    let code = body.code.as_slice();
    let len = code.len();
    let limits = VerifyLimits {
        max_regs: body.max_regs,
        consts: body.consts.as_slice(),
        atoms: body.atoms.len(),
        ics: body.ics.len(),
        upvalues: body.upvalues.len(),
        children: body.child_chunks.len(),
    };
    let mut boundaries: SmallVec<[u64; 4]> = SmallVec::new();
    let words = len.div_ceil(64) + 1;
    boundaries.resize(words, 0);
    let mut jumps: SmallVec<[(usize, i64); 8]> = SmallVec::new();
    let mut pc = 0usize;
    let mut last = None;
    {
        let boundary_slice: &mut [u64] = &mut boundaries;
        // Hold the word that pc falls in and write it out only when pc leaves it.
        let mut boundary_index = 0usize;
        let mut boundary_word = 0u64;
        while pc < len {
            let word = code[pc];
            let index = pc >> 6;
            if index != boundary_index {
                boundary_slice[boundary_index] = boundary_word;
                boundary_index = index;
                boundary_word = 0;
            }
            boundary_word |= 1u64 << (pc & 63);
            let next = verify_instruction(code, pc, word, limits, &mut jumps)?;
            last = Some((pc, word));
            pc = next;
        }
        boundary_slice[boundary_index] = boundary_word;
        if pc != len {
            return Err(invalid("instruction extends past end of code"));
        }
        let ends_safely = last.is_some_and(|(last_pc, word)| ends_with_safe_op(len, last_pc, word));
        if !ends_safely {
            return Err(invalid("code does not end with a return or throw"));
        }
        boundary_slice[len >> 6] |= 1u64 << (len & 63);
    }
    verify_body_start(body.body_start as usize, len, &boundaries)?;
    if !jumps.is_empty() {
        verify_jumps(&jumps, len, &boundaries)?;
    }
    if !body.handlers.is_empty() {
        verify_handlers(body, &boundaries)?;
    }
    if !body.ics.is_empty() || !body.pics.is_empty() {
        verify_ic_tables(body)?;
    }
    Ok(())
}
