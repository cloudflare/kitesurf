// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Bytecode compiler pipeline: scope analysis, destination-driven emission, verifier, and swap.

pub mod bytecode;

mod class;
mod const_fold;
mod dynamic_scope;
mod emit;
pub(crate) mod expr;
mod function;
mod ic_slots;
pub mod lazy;
pub mod lazy_store;
mod lazy_snapshot;
pub(crate) mod analyze;
mod module;
mod operand_order;
mod pattern;
mod private_names;
mod retarget;
pub(crate) mod scope;
pub(crate) mod spill;
mod stmt;
pub(crate) mod swap;
pub(crate) mod verify;
#[cfg(test)]
mod tests;

pub(crate) use module::module_root_bindings;
pub use emit::verify_chunk;
#[cfg(test)]
pub(crate) use bytecode::decode::instruction_words;

use crate::atom::{Atom, AtomTable};
use crate::branchless::branchless_lower_bound;
use crate::cold_sort::cold_sort_indices;
use crate::compiler::bytecode::{ChunkArena, ChunkFlags};
use crate::compiler::emit::{Compiler, ModuleEmit};
use crate::compiler::module::ModulePart;
use crate::error::JsError;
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

    let index = branchless_lower_bound(&f.fixups, at, |fixup| fixup.pc);
    let fixup = f.fixups.get(index)?;
    if fixup.pc != at {
        return None;
    }
    Some(fixup.label)
struct PendingExpansion {
    old_pc: usize,
    replacement: u32,
    inserted: u32,
    label: usize,
    kind: emit::FixupKind,
    new_pc: usize,
}

    match kind {
        emit::FixupKind::Fused { op, a, b } => {
            };
            (
            )
        }
        emit::FixupKind::Rel16 { op, a } => {
            let invert = match op {
                bytecode::Opcode::JmpIfFalse => bytecode::Opcode::JmpIfTrue,
                bytecode::Opcode::JmpIfTrue => bytecode::Opcode::JmpIfFalse,
                _ => bytecode::Opcode::JmpIfTrue,
            };
            (
                bytecode::encode_abx(invert, a, 1),
                bytecode::encode_sjx(bytecode::Opcode::Jmp, 0),
                emit::FixupKind::Rel24,
            )
        }
        _ => unreachable!("only fused and 16-bit fixups expand"),
    }
}

fn expand_unfit_pass(f: &mut emit::FuncCtx, fused: bool) -> CResult<bool> {
    let mut expansions: Vec<PendingExpansion> = Vec::new();
    let mut expansion_of: Vec<Option<usize>> = vec![None; old_fixups.len()];
    for (index, fixup) in old_fixups.iter().enumerate() {
        let matching = match fixup.kind {
            emit::FixupKind::Fused { .. } => fused,
            emit::FixupKind::Rel16 { .. } => !fused,
            _ => false,
        };
        if !matching {
            continue;
        }
        let delta = target_delta(f, fixup).unwrap_or(0);
        let fits = if fused {
            (i8::MIN as i64..=i8::MAX as i64).contains(&delta)
        } else {
            (i16::MIN as i64..=i16::MAX as i64).contains(&delta)
        };
        if fits {
            continue;
        }
        expansion_of[index] = Some(expansions.len());
        expansions.push(PendingExpansion {
            old_pc: fixup.pc,
            replacement,
            inserted,
            label: fixup.label,
            kind,
            new_pc: 0,
        });
    }
    if expansions.is_empty() {
        f.fixups = old_fixups;
        return Ok(false);
    }
    let mut order: Vec<usize> = (0..expansions.len()).collect();
    cold_sort_indices(&mut order, &mut |left, right| {
        (expansions[left].old_pc, left).cmp(&(expansions[right].old_pc, right))
    });
    let old_len = f.code.len();
    let mut new_code = Vec::with_capacity(old_len + expansions.len());
    let mut remap = vec![0usize; old_len + 1];
    let mut next = 0usize;
    for (pc, remap_slot) in remap.iter_mut().enumerate().take(old_len) {
        *remap_slot = new_code.len();
        while next < order.len() && expansions[order[next]].old_pc < pc {
            next += 1;
        }
        let expanded = if next < order.len() && expansions[order[next]].old_pc == pc {
            let index = order[next];
            new_code.push(expansions[index].replacement);
            new_spans.push(span);
            new_code.push(expansions[index].inserted);
            new_spans.push(span);
            next += 1;
            true
        } else {
            false
        };
        if !expanded {
            new_code.push(f.code[pc]);
            new_spans.push(span);
        }
    }
    remap[old_len] = new_code.len();
    let mut new_fixups = Vec::with_capacity(old_fixups.len());
    for (index, fixup) in old_fixups.into_iter().enumerate() {
        let Some(exp_index) = expansion_of[index] else {
            let pc = fixup.pc.min(old_len);
            new_fixups.push(emit::Fixup {
                pc: remap[pc],
                ..fixup
            });
            continue;
        };
        let expansion = &expansions[exp_index];
        new_fixups.push(emit::Fixup {
            pc: expansion.new_pc,
            label: expansion.label,
            kind: expansion.kind,
        });
    }
    for label in f.labels.iter_mut().flatten() {
        if *label <= old_len {
            *label = remap[*label];
        }
    }
    f.code = new_code;
    f.spans = new_spans;
    f.fixups = smallvec::SmallVec::from_vec(new_fixups);
    Ok(true)
}

pub(crate) fn resolve_jumps(f: &mut emit::FuncCtx) -> CResult<()> {
    loop {
        let fused = expand_unfit_pass(f, true)?;
        let rel16 = expand_unfit_pass(f, false)?;
        if !fused && !rel16 {
            break;
        }
    }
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
    let _nesting = crate::nesting::start();
    let (arena, strings) = (&program.arena, &program.arena.strings);
    spill::compile_or_spill(heap, atoms, chunks, |heap, atoms, chunks, spill| {
        Compiler::new(arena, strings, heap, atoms, chunks, spill)
            .compile_root(program, None, strict)
    })
}

/// Compiles a parsed script with a lazy store attached to the compiler.
pub fn compile_script_in_vm(
    program: &Program,
    heap: &mut Heap,
    atoms: &mut AtomTable,
    chunks: &mut ChunkArena,
    strict: bool,
    script: u32,
) -> Result<ChunkId, JsError> {
    let _nesting = crate::nesting::start();
    store.begin();
    let policy = store.policy;
    let proposals = store.proposals;
    let (arena, strings) = (&program.arena, &program.arena.strings);
    let result = spill::compile_or_spill(heap, atoms, chunks, |heap, atoms, chunks, spill| {
        let mut compiler = Compiler::new(arena, strings, heap, atoms, chunks, spill);
        compiler.lazy_script = script;
        compiler.lazy_origin = 0;
        compiler.lazy_policy = policy;
        compiler.proposals = proposals;
        let result = compiler.compile_root(program, None, strict);
        *store = compiler.lazy_store.take().unwrap_or_default();
        result
    });
    result.map_err(PError::into_inner)
}

/// Compiles a parsed ES module into a new entry chunk (always strict).
pub fn compile_module(
    program: &Program,
    heap: &mut Heap,
    atoms: &mut AtomTable,
    chunks: &mut ChunkArena,
) -> Result<ChunkId, JsError> {
    compile_module_part(program, ModulePart::Whole, heap, atoms, chunks, None)
        .map_err(PError::into_inner)
}

/// Compiles a parsed ES module into a link chunk and the body chunk that must run after it.
pub(crate) fn compile_linked_module(
    program: &Program,
    heap: &mut Heap,
    atoms: &mut AtomTable,
    chunks: &mut ChunkArena,
    rename: &FxHashMap<Atom, Atom>,
    meta: Atom,
) -> Result<(ChunkId, ChunkId), JsError> {
    let mut part = |part| {
        compile_module_part(program, part, heap, atoms, chunks, Some((rename, meta)))
            .map_err(PError::into_inner)
    };
    Ok((part(ModulePart::Link)?, part(ModulePart::Body)?))
}

fn compile_module_part(
    program: &Program,
    part: ModulePart,
    heap: &mut Heap,
    atoms: &mut AtomTable,
    chunks: &mut ChunkArena,
    module: Option<(&FxHashMap<Atom, Atom>, Atom)>,
) -> CResult<ChunkId> {
    let _nesting = crate::nesting::start();
    let (arena, strings) = (&program.arena, &program.arena.strings);
    let id = spill::compile_or_spill(heap, atoms, chunks, move |heap, atoms, chunks, spill| {
        let mut compiler = Compiler::new(arena, strings, heap, atoms, chunks, spill);
        compiler.module = module.map(|(rename, meta)| ModuleEmit { rename, meta });
        compiler.compile_root(program, Some(part), true)
    })?;
    if part != ModulePart::Link
        && program.has_top_level_await
    {
    }
    Ok(id)
}
