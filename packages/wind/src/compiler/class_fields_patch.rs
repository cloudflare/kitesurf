// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Constructor field-patch bytecode helpers for class field initialization.

use crate::compiler::bytecode::*;
use crate::error::Span;
use crate::parser::PError as JsError;

#[optimize(size)]
pub(super) fn prepend_code(body: &mut ChunkBody, prefix: &[u32], span: Span) {
    let mut code = Vec::with_capacity(prefix.len() + body.code.len());
    code.extend_from_slice(prefix);
    code.extend_from_slice(&body.code);
    body.code = code.into_boxed_slice();
    let mut spans = body.spans.unpack();
    spans.splice(0..0, core::iter::repeat_n(span, prefix.len()));
    body.set_spans(&spans);
    let shift = prefix.len() as u32;
    for handler in body.handlers_mut() {
        handler.try_start += shift;
        handler.try_end += shift;
        handler.handler_pc += shift;
    }
}

/// Inserts `insert` immediately after every `SuperConstruct` instruction; jumps
/// and handlers relocate through the old-to-new word index map.
#[optimize(size)]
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
        let width = crate::compiler::bytecode::decode::instruction_words(word);
        let target = crate::compiler::bytecode::decode::jump_target(&old_code, i, word);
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
        let delta = target
            - (new_pc as i64 + crate::compiler::bytecode::decode::instruction_words(header) as i64);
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
            Opcode::StepLtJmp => {
                let delta = target - new_pc as i64;
                if (-127..0).contains(&delta) {
                    new_code[new_pc] = encode_abci(
                        Opcode::StepLtJmp,
                        decode_a(header),
                        decode_b(header),
                        delta as i8,
                    );
                } else {
                    let a = decode_a(header);
                    let back = ((target - 1) - (new_pc as i64 + 2)) as i32;
                    new_code[new_pc] = encode_abci(Opcode::UpdateNumericJmp, a, a, 1);
                    if new_pc + 1 < new_code.len() {
                        new_code[new_pc + 1] = (back as u32) & 0x00FF_FFFF;
                    }
                }
            }
            Opcode::Ext if decode_a(header) == ExtOp::FindScope as u8 => {
                if new_pc + 1 < new_code.len() {
                    debug_assert!((1..=i64::from(u8::MAX)).contains(&delta));
                    new_code[new_pc + 1] =
                        (new_code[new_pc + 1] & 0x00FF_FFFF) | ((delta as u32) << 24);
                }
            }
            _ => {
                if new_pc + 1 < new_code.len() {
                    new_code[new_pc + 1] =
                        (new_code[new_pc + 1] & 0xFF00_0000) | ((delta as u32) & 0x00FF_FFFF);
                }
            }
        }
    }
    for handler in body.handlers_mut() {
        for pc in [
            &mut handler.try_start,
            &mut handler.try_end,
            &mut handler.handler_pc,
        ] {
            *pc = map.get(*pc as usize).copied().unwrap_or(*pc);
        }
    }
    body.code = new_code.into_boxed_slice();
    body.set_spans(&new_spans);
    Ok(())
}
