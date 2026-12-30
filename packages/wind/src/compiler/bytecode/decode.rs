// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Instruction width and jump target decoding shared with the emitter and verifier.

use super::{ExtOp, Opcode, decode_a, decode_imm8, decode_op, decode_sbx, decode_sjx};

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
        | Opcode::SetGlobalSlot
        | Opcode::InstanceOfJmp => 2,
        _ => 1,
    }
}

#[optimize(size)]
fn ext_jumps(raw: u8) -> bool {
    matches!(
        ExtOp::from_byte(raw),
        Some(
            ExtOp::ForInNext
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
        | Opcode::CmpConstJmp
        | Opcode::InstanceOfJmp => {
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
