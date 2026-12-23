// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Constructor field-patch bytecode helpers for class field initialization.

use crate::compiler::bytecode::*;
use crate::error::Span;
use crate::parser::PError as JsError;

pub(super) fn prepend_code(body: &mut ChunkBody, prefix: &[u32], span: Span) {
    body.code.splice(0..0, prefix.iter().copied());
    let mut spans = body.spans.unpack();
    spans.splice(0..0, core::iter::repeat_n(span, prefix.len()));
    body.spans = SpanTable::pack(&spans);
    let shift = prefix.len() as u32;
    for handler in &mut body.handlers {
        handler.try_start += shift;
        handler.try_end += shift;
        handler.handler_pc += shift;
    }
}

fn sign_extend_24(value: u32) -> i64 {
    ((value as i32) << 8 >> 8) as i64
}

fn jump_target(old_code: &[u32], pc: usize, word: u32) -> Option<i64> {
    match decode_op(word) {
        Opcode::Jmp => Some(pc as i64 + 1 + i64::from(decode_sjx(word))),
        Opcode::JmpIfFalse | Opcode::JmpIfTrue => Some(pc as i64 + 1 + i64::from(decode_sbx(word))),
        Opcode::LtJmpFalse | Opcode::LeJmpFalse | Opcode::EqJmpFalse => {
            Some(pc as i64 + 1 + i64::from(decode_imm8(word)))
        }
        Opcode::LtJmpFalseImm
        | Opcode::LeJmpFalseImm
        | Opcode::EqJmpFalseImm
        | Opcode::AddIntImmJmp
        | Opcode::UpdateNumericJmp
        | Opcode::CmpJmp
        | Opcode::CmpImmJmp
        | Opcode::CmpPrimJmp
        | Opcode::CmpConstJmp => Some(pc as i64 + 2 + sign_extend_24(old_code[pc + 1])),
        Opcode::Ext => {
            let sub = decode_a(word);
            if (ExtOp::IterOpen as u8..=ExtOp::IterSkipClose as u8).contains(&sub)
                || sub == ExtOp::IterNext as u8
                || sub == ExtOp::ForInNext as u8
                || sub == ExtOp::JmpIfNullish as u8
                || sub == ExtOp::JmpIfNotNullish as u8
            {
                Some(pc as i64 + 2 + sign_extend_24(old_code[pc + 1]))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Inserts `insert` immediately after every `SuperConstruct` instruction; jumps
/// and handlers relocate through the old-to-new word index map.
pub(super) fn insert_fields_after_super(
    body: &mut ChunkBody,
    insert: &[u32],
    span: Span,
) -> Result<(), JsError> {
    let old_code = core::mem::take(&mut body.code);
    let old_spans = body.spans.unpack();
    let old_len = old_code.len();
    let mut new_code: Vec<u32> = Vec::with_capacity(old_len + insert.len() * 2);
    let mut new_spans: Vec<Span> = Vec::with_capacity(old_len + insert.len() * 2);
    let mut map: Vec<u32> = vec![0; old_len + 1];
    let mut jumps: Vec<(usize, i64)> = Vec::new();
    let mut i = 0usize;
    while i < old_len {
        map[i] = new_code.len() as u32;
        let word = old_code[i];
        let op = decode_op(word);
        let width = crate::compiler::instruction_words(word);
        let target = jump_target(&old_code, i, word);
        let new_pc = new_code.len();
        let end = (i + width).min(old_len);
        new_code.extend_from_slice(&old_code[i..end]);
        new_spans.extend((i..end).map(|k| old_spans.get(k).copied().unwrap_or(span)));
        if let Some(old_target) = target {
            jumps.push((new_pc, old_target));
        }
        if op == Opcode::Ext && decode_a(word) == ExtOp::SuperConstruct as u8 {
            for &ins in insert {
                new_code.push(ins);
                new_spans.push(span);
            }
        }
        i += width;
    }
    map[old_len] = new_code.len() as u32;
    for (new_pc, old_target) in jumps {
        let target = map
            .get(old_target.max(0) as usize)
            .copied()
            .unwrap_or(new_code.len() as u32) as i64;
        let header = new_code[new_pc];
        let delta = target - (new_pc as i64 + crate::compiler::instruction_words(header) as i64);
        match decode_op(header) {
            Opcode::Jmp => new_code[new_pc] = encode_sjx(Opcode::Jmp, delta as i32),
            Opcode::JmpIfFalse | Opcode::JmpIfTrue => {
                new_code[new_pc] =
                    encode_abx(decode_op(header), decode_a(header), delta as i16 as u16);
            }
            Opcode::LtJmpFalse | Opcode::LeJmpFalse | Opcode::EqJmpFalse => {
                new_code[new_pc] = encode_abci(
                    decode_op(header),
                    decode_a(header),
                    decode_b(header),
                    delta as i8,
                );
            }
            _ => {
                if new_pc + 1 < new_code.len() {
                    new_code[new_pc + 1] =
                        (new_code[new_pc + 1] & 0xFF00_0000) | ((delta as u32) & 0x00FF_FFFF);
                }
            }
        }
    }
    for handler in &mut body.handlers {
        for pc in [
            &mut handler.try_start,
            &mut handler.try_end,
            &mut handler.handler_pc,
        ] {
            *pc = map.get(*pc as usize).copied().unwrap_or(*pc);
        }
    }
    body.code = new_code;
    body.spans = SpanTable::pack(&new_spans);
    Ok(())
}
