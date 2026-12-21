// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Bytecode compiler pipeline: scope analysis, destination-driven emission, verifier, and swap.

pub mod bytecode;

mod class;
mod const_fold;
mod dynamic_scope;
mod emit;
mod expr;
mod function;
mod ic_slots;
pub mod lazy;
mod module;
mod operand_order;
mod pattern;
mod private_names;
mod retarget;
mod scope;
pub mod single_pass;
mod stmt;
mod swap;
mod verify;
#[cfg(test)]
mod tests;

pub use emit::verify_chunk;
pub(crate) use swap::SWAP_VERSION;
pub use swap::{crc32, deserialize_chunk, evict_chunk, restore_chunk, serialize_chunk};
pub(crate) use verify::instruction_words;

use crate::atom::AtomTable;
use crate::compiler::bytecode::{ChunkArena, ChunkFlags};
use crate::compiler::emit::Compiler;
use crate::compiler::module::ModulePart;
use crate::error::JsError;
use crate::module::tla::contains_module_top_level_await;
use crate::heap::Heap;
use crate::parser::PError;
use crate::parser::ast::Program;
use crate::value::ChunkId;

type CResult<T> = Result<T, PError>;

pub(crate) fn label_pos(f: &emit::FuncCtx, label: usize) -> CResult<usize> {
    f.labels
        .get(label)
        .copied()
        .flatten()
        .ok_or_else(|| PError::new(crate::error::ErrorKind::InternalError, "unbound label"))
}

fn target_delta(f: &emit::FuncCtx, fixup: &emit::Fixup) -> CResult<i64> {
    Ok(label_pos(f, fixup.label)? as i64 - (fixup.pc as i64 + 1))
}

fn find_unfit(f: &emit::FuncCtx, fused: bool) -> Option<usize> {
    for (idx, fixup) in f.fixups.iter().enumerate() {
        if !matches!(
            (fused, fixup.kind),
            (true, emit::FixupKind::Fused { .. }) | (false, emit::FixupKind::Rel16 { .. })
        ) {
            continue;
        }
        let delta = target_delta(f, fixup).unwrap_or(0);
        let bad = if fused {
            delta < i8::MIN as i64 || delta > i8::MAX as i64
        } else {
            delta < i16::MIN as i64 || delta > i16::MAX as i64
        };
        if bad {
            return Some(idx);
        }
    }
    None
}

fn expand_one(f: &mut emit::FuncCtx, index: usize, fused: bool) {
    let fixup = f.fixups[index];
    let span = f.spans.get(fixup.pc).copied().unwrap_or_default();
    if fused {
        let emit::FixupKind::Fused { op, a, b } = fixup.kind else {
            return;
        };
        let cmp = match op {
            bytecode::Opcode::LtJmpFalse => bytecode::Opcode::Lt,
            bytecode::Opcode::LeJmpFalse => bytecode::Opcode::Le,
            bytecode::Opcode::EqJmpFalse => bytecode::Opcode::StrictEq,
            _ => bytecode::Opcode::Lt,
        };
        f.code[fixup.pc] = bytecode::encode_abc(cmp, 255, a, b);
        f.used_scratch = true;
        f.fixups.remove(index);
        f.insert_word(
            fixup.pc + 1,
            bytecode::encode_abx(bytecode::Opcode::JmpIfFalse, 255, 0),
            span,
        );
        f.fixups.push(emit::Fixup {
            pc: fixup.pc + 1,
            label: fixup.label,
            kind: emit::FixupKind::Rel16 {
                op: bytecode::Opcode::JmpIfFalse,
                a: 255,
            },
        });
        return;
    }
    let emit::FixupKind::Rel16 { op, a } = fixup.kind else {
        return;
    };
    let invert = match op {
        bytecode::Opcode::JmpIfFalse => bytecode::Opcode::JmpIfTrue,
        bytecode::Opcode::JmpIfTrue => bytecode::Opcode::JmpIfFalse,
        _ => bytecode::Opcode::JmpIfTrue,
    };
    f.code[fixup.pc] = bytecode::encode_abx(invert, a, 1);
    f.fixups.remove(index);
    f.insert_word(
        fixup.pc + 1,
        bytecode::encode_sjx(bytecode::Opcode::Jmp, 0),
        span,
    );
    f.fixups.push(emit::Fixup {
        pc: fixup.pc + 1,
        label: fixup.label,
        kind: emit::FixupKind::Rel24,
    });
}

pub(crate) fn resolve_jumps(f: &mut emit::FuncCtx) -> CResult<()> {
    for fused in [true, false] {
        while let Some(index) = find_unfit(f, fused) {
            expand_one(f, index, fused);
        }
    }
    let fixups = std::mem::take(&mut f.fixups);
    for fixup in fixups {
        let target = label_pos(f, fixup.label)? as i64;
        let delta = target - (fixup.pc as i64 + 1);
        match fixup.kind {
            emit::FixupKind::Fused { op, a, b } => {
                if !(i8::MIN as i64..=i8::MAX as i64).contains(&delta) {
                    return Err(PError::new(
                        crate::error::ErrorKind::InternalError,
                        "fused jump delta out of range",
                    ));
                }
                f.code[fixup.pc] = bytecode::encode_abci(op, a, b, delta as i8);
            }
            emit::FixupKind::Rel16 { op, a } => {
                if !(i16::MIN as i64..=i16::MAX as i64).contains(&delta) {
                    return Err(PError::new(
                        crate::error::ErrorKind::InternalError,
                        "conditional jump delta out of range",
                    ));
                }
                f.code[fixup.pc] = bytecode::encode_abx(op, a, delta as i16 as u16);
            }
            emit::FixupKind::Rel24 => {
                if !(-(1 << 23)..=(1 << 23) - 1).contains(&delta) {
                    return Err(PError::new(
                        crate::error::ErrorKind::InternalError,
                        "jump delta out of 24-bit range",
                    ));
                }
                f.code[fixup.pc] = bytecode::encode_sjx(bytecode::Opcode::Jmp, delta as i32);
            }
            emit::FixupKind::ExtRel24 => {
                let delta = target - (fixup.pc as i64 + 2);
                if !(-(1 << 23)..=(1 << 23) - 1).contains(&delta) {
                    return Err(PError::new(
                        crate::error::ErrorKind::InternalError,
                        "ext jump delta out of 24-bit range",
                    ));
                }
                if let Some(word) = f.code.get_mut(fixup.pc + 1) {
                    *word = (delta as i32 as u32) & 0x00FF_FFFF;
                }
            }
        }
    }
    Ok(())
}

/// Compiles a parsed script into a new entry chunk.
pub fn compile_script(
    program: &Program,
    heap: &mut Heap,
    atoms: &mut AtomTable,
    chunks: &mut ChunkArena,
    strict: bool,
) -> Result<ChunkId, JsError> {
    compile_script_inner(program, heap, atoms, chunks, strict).map_err(PError::into_inner)
}

fn compile_script_inner(
    program: &Program,
    heap: &mut Heap,
    atoms: &mut AtomTable,
    chunks: &mut ChunkArena,
    strict: bool,
) -> CResult<ChunkId> {
    let mut compiler = Compiler::new(
        &program.arena,
        &program.arena.strings,
        heap,
        atoms,
        chunks,
        strict,
    );
    compiler.compile_root(program, None, strict)
}

/// Compiles a parsed ES module into a new entry chunk (always strict).
pub fn compile_module(
    program: &Program,
    heap: &mut Heap,
    atoms: &mut AtomTable,
    chunks: &mut ChunkArena,
) -> Result<ChunkId, JsError> {
    compile_module_part(program, ModulePart::Whole, heap, atoms, chunks).map_err(PError::into_inner)
}

/// Compiles a parsed ES module into a link chunk and the body chunk that must run after it.
pub(crate) fn compile_linked_module(
    program: &Program,
    heap: &mut Heap,
    atoms: &mut AtomTable,
    chunks: &mut ChunkArena,
) -> Result<(ChunkId, ChunkId), JsError> {
    let mut part =
        |part| compile_module_part(program, part, heap, atoms, chunks).map_err(PError::into_inner);
    Ok((part(ModulePart::Link)?, part(ModulePart::Body)?))
}

fn compile_module_part(
    program: &Program,
    part: ModulePart,
    heap: &mut Heap,
    atoms: &mut AtomTable,
    chunks: &mut ChunkArena,
) -> CResult<ChunkId> {
    let mut compiler = Compiler::new(
        &program.arena,
        &program.arena.strings,
        heap,
        atoms,
        chunks,
        true,
    );
    let id = compiler.compile_root(program, Some(part), true)?;
    if part != ModulePart::Link
        && contains_module_top_level_await(program)
        && let Some(body) = chunks.get_mut(id).and_then(|chunk| chunk.as_resident_mut())
    {
        body.flags.0 |= ChunkFlags::ASYNC;
    }
    Ok(id)
}
