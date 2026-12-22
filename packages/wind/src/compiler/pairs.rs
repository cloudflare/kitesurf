// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Finds instructions that are followed by one of the same kind. The first of them can then do
//! the work of both, because finding out what to do next costs as much as a move or a read.

use super::bytecode::{Opcode, decode_op};
use super::verify::instruction_words;

/// Only the first instruction changes. The second one stays complete, so that jumps to it keep
/// working, and so that the first can leave it to the loop when it needs a slow path.
pub(super) fn mark_pairs(code: &mut [u32]) {
    let mut pc = 0;
    while pc + 1 < code.len() {
        let word = code[pc];
        let pair = match (decode_op(word), decode_op(code[pc + 1])) {
            (Opcode::Mov, Opcode::Mov) => Opcode::MovPair,
            (Opcode::GetPropIc, Opcode::GetPropIc) => Opcode::GetPropPair,
            _ => {
                pc += instruction_words(word);
                continue;
            }
        };
        code[pc] = (word & !0xFF) | pair as u32;
        pc += 2;
    }
}

/// The kind of an instruction no matter whether it starts a pair.
#[cfg(test)]
pub(crate) fn single_op(word: u32) -> Opcode {
    match decode_op(word) {
        Opcode::MovPair => Opcode::Mov,
        Opcode::GetPropPair => Opcode::GetPropIc,
        op => op,
    }
}
