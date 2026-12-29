// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Joins neighbouring instructions into one before a chunk is finished.

use alloc::vec::Vec;

use super::decode::{instruction_words, jump_target};
use super::{ChunkBody, Opcode, decode_a, decode_b, decode_imm8, decode_op, decode_sjx, encode_abci};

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
    for handler in body.handlers() {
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
    let body_start = body.body_start() as usize;
    if body_start <= len {
        targets[body_start] = true;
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
