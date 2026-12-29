// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Bytecode compiler pipeline: scope analysis, destination-driven emission, verifier, and swap.

mod buffers;
pub mod bytecode;

pub(crate) mod case_table;
#[cfg(test)]
mod proof_facts;
mod strict_key;
mod class;
use alloc::vec;
use alloc::boxed::Box;
use alloc::vec::Vec;

pub(crate) use class::private_atom;
mod const_fold;
mod dynamic_scope;
mod emit;
pub(crate) mod expr;
mod function;
mod ic_slots;
pub mod lazy;
pub mod lazy_store;
pub(crate) mod lazy_table;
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
mod tail_loop;
pub(crate) mod verify;
#[cfg(test)]
mod tests;

pub(crate) use module::module_root_bindings;
pub use emit::verify_chunk;
pub use swap::{deserialize_chunk, serialize_chunk};
pub(crate) use swap::restore_chunk;
#[cfg(test)]
pub(crate) use swap::{evict_chunk, evict_chunk_round};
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
use crate::collections::FxHashMap;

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

/// Jumps to follow before a chain of them is left alone. Nested statements rarely end in more
/// than two or three, and a loop without a body jumps in a circle.
const MAX_HOPS: usize = 4;

/// Lets each jump to another jump go where that one goes. Iterator instructions stay as they are,
/// because only the jumps of the interpreter loop count a round when they go back.
fn thread_jumps(f: &mut emit::FuncCtx) {
    if !crate::tuning::LOOP_AT_END {
        return;
    }
    // Parameter-default jumps before a generator's body start must remain in the prologue.
    // Jumps inside the body still thread as long as they stay at or after that boundary.
    let body_start = f
        .body_label
        .and_then(|label| f.labels.get(label).copied().flatten())
        .unwrap_or(0);
    let resumes = f.flags & (ChunkFlags::GENERATOR | ChunkFlags::ASYNC) != 0;
    for index in 0..f.fixups.len() {
        let fixup = f.fixups[index];
        if resumes && fixup.pc < body_start {
            continue;
        }
        let op = f.code.get(fixup.pc).map(|&word| bytecode::decode_op(word));
        if op.is_none_or(|op| op == bytecode::Opcode::Ext) {
            continue;
        }
        let distance =
            |label| label_pos(f, label).map_or(i64::MAX, |at| at as i64 - fixup.pc as i64);
        // These two do not count the rounds of a loop, so they have to leave that to the jump they
        // lead to. A test for a text at the end of a loop body leads to one that goes back.
        let only_ahead = matches!(fixup.kind, emit::FixupKind::Case)
            || op == Some(bytecode::Opcode::CmpConstJmp);
        let mut label = fixup.label;
        for _ in 0..MAX_HOPS {
            let next = jump_behind(f, label);
            let Some(next) = next.filter(|&next| {
                (!only_ahead || distance(next) > 0)
                    && (!resumes || label_pos(f, next).is_ok_and(|at| at >= body_start))
            }) else {
                break;
            };
            label = next;
        }
        // A short comparison would need a longer form to jump further.
        let short = matches!(fixup.kind, emit::FixupKind::Fused { .. });
        if !short || distance(label).unsigned_abs() <= i8::MAX as u64 / 2 {
            f.fixups[index].label = label;
        }
    }
}

/// Returns the target of the plain jump that `label` marks.
/// The fixups are in the order of the code, since each is noted as its jump is emitted.
fn jump_behind(f: &emit::FuncCtx, label: usize) -> Option<usize> {
    let at = f.labels.get(label).copied().flatten()?;
    if bytecode::decode_op(*f.code.get(at)?) != bytecode::Opcode::Jmp {
        return None;
    }
    let index = branchless_lower_bound(&f.fixups, at, |fixup| fixup.pc);
    let fixup = f.fixups.get(index)?;
    if fixup.pc != at {
        return None;
    }
    Some(fixup.label)
}

struct PendingExpansion {
    old_pc: usize,
    replacement: u32,
    inserted: u32,
    label: usize,
    kind: emit::FixupKind,
    new_pc: usize,
}

fn expansion_words(kind: emit::FixupKind) -> (u32, u32, emit::FixupKind) {
    match kind {
        emit::FixupKind::Fused { op, a, b } => {
            let test = match op {
                bytecode::Opcode::LeJmpFalse => bytecode::CompareTest::Le,
                bytecode::Opcode::EqJmpFalse => bytecode::CompareTest::StrictEq,
                _ => bytecode::CompareTest::Lt,
            };
            (
                bytecode::encode_abc(bytecode::Opcode::CmpJmp, a, b, 0),
                test.payload(false),
                emit::FixupKind::ExtRel24,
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
    // Most functions are too short for any jump to be out of reach, and looking at each jump to
    // find that out would show up when a page loads code.
    let reach = if fused {
        i8::MAX as usize
    } else {
        i16::MAX as usize
    };
    if f.code.len() <= reach {
        return Ok(false);
    }
    let old_fixups = core::mem::take(&mut f.fixups);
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
        let (replacement, inserted, kind) = expansion_words(fixup.kind);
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
    let old_spans = f.spans.take_table();
    let mut reader = old_spans.reader();
    let mut rem = 0usize;
    let mut cur_span = crate::error::Span::default();
    let mut new_spans = bytecode::SpanWriter::with_capacity(old_spans.runs.len());
    let mut remap = vec![0usize; old_len + 1];
    let mut next = 0usize;
    for (pc, remap_slot) in remap.iter_mut().enumerate().take(old_len) {
        *remap_slot = new_code.len();
        if rem == 0 {
            if let Some(count) = reader.step_limited(old_len - pc) {
                rem = count;
                cur_span = reader.span();
            } else {
                rem = old_len - pc;
                cur_span = crate::error::Span::default();
            }
        }
        rem -= 1;
        let span = cur_span;
        while next < order.len() && expansions[order[next]].old_pc < pc {
            next += 1;
        }
        let expanded = if next < order.len() && expansions[order[next]].old_pc == pc {
            let index = order[next];
            // The inserted word is either the second one of an instruction or a jump of its own.
            let jumps_itself = !matches!(expansions[index].kind, emit::FixupKind::ExtRel24);
            expansions[index].new_pc = new_code.len() + usize::from(jumps_itself);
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

fn iter_step_skip_done(code: &[u32], pc: usize, target: usize) -> u32 {
    let hdr = code[pc];
    if bytecode::decode_op(hdr) != bytecode::Opcode::Ext
        || bytecode::decode_a(hdr) != bytecode::ExtOp::IterStep as u8
        || target + 1 >= code.len()
    {
        return 0;
    }
    let next = code[target];
    let exhausted = ((bytecode::decode_bx(hdr) >> 8) as u8).wrapping_add(2);
    if bytecode::decode_op(next) == bytecode::Opcode::JmpIfTrue
        && bytecode::decode_a(next) == exhausted
    {
        bytecode::ITER_STEP_SKIP_DONE
    } else {
        0
    }
}

pub(crate) fn resolve_jumps(f: &mut emit::FuncCtx) -> CResult<()> {
    if f.fixups.is_empty() {
        return Ok(());
    }
    if f.fixups.len() > 1 {
        thread_jumps(f);
    }
    loop {
        let fused = expand_unfit_pass(f, true)?;
        let rel16 = expand_unfit_pass(f, false)?;
        if !fused && !rel16 {
            break;
        }
    }
    for index in 0..f.fixups.len() {
        let fixup = f.fixups[index];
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
            emit::FixupKind::Rel24 | emit::FixupKind::Case => {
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
                let flag = iter_step_skip_done(&f.code, fixup.pc, target as usize);
                if let Some(word) = f.code.get_mut(fixup.pc + 1) {
                    *word = (*word & 0xFF00_0000) | flag | ((delta as i32 as u32) & 0x00FF_FFFF);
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
    store: &mut lazy_store::LazyStore,
    script: u32,
) -> Result<ChunkId, JsError> {
    let _nesting = crate::nesting::start();
    store.begin();
    let policy = store.policy;
    let proposals = store.proposals;
    let (arena, strings) = (&program.arena, &program.arena.strings);
    let result = spill::compile_or_spill(heap, atoms, chunks, |heap, atoms, chunks, spill| {
        chunks.body_bytes = chunks.body_bytes.saturating_sub(store.undo_pending());
        let mut compiler = Compiler::new(arena, strings, heap, atoms, chunks, spill);
        compiler.lazy_script = script;
        compiler.lazy_origin = 0;
        compiler.lazy_policy = policy;
        compiler.proposals = proposals;
        compiler.lazy_store = Some(core::mem::take(store));
        let result = compiler.compile_root(program, None, strict);
        *store = compiler.lazy_store.take().unwrap_or_default();
        result
    });
    result.map_err(PError::into_inner)
}

pub(crate) fn compile_script_in_vm_pending(
    program: &Program,
    heap: &mut Heap,
    atoms: &mut AtomTable,
    chunks: &mut ChunkArena,
    strict: bool,
    store: &mut lazy_store::LazyStore,
    script: u32,
) -> Result<Box<buffers::PendingChunk>, JsError> {
    let _nesting = crate::nesting::start();
    store.begin();
    let policy = store.policy;
    let proposals = store.proposals;
    let (arena, strings) = (&program.arena, &program.arena.strings);
    let result = spill::compile_or_spill(heap, atoms, chunks, |heap, atoms, chunks, spill| {
        chunks.body_bytes = chunks.body_bytes.saturating_sub(store.undo_pending());
        let mut compiler = Compiler::new(arena, strings, heap, atoms, chunks, spill);
        compiler.lazy_script = script;
        compiler.lazy_origin = 0;
        compiler.lazy_policy = policy;
        compiler.proposals = proposals;
        compiler.lazy_store = Some(core::mem::take(store));
        let result = compiler.compile_root_pending(program, None, strict);
        *store = compiler.lazy_store.take().unwrap_or_default();
        result
    });
    result.map_err(PError::into_inner)
}

/// Compiles one parsed function node directly without a one-shot script wrapper chunk.
/// Used by `new Function` so each created closure needs no wrapper chunk or call frame.
pub(crate) fn compile_function_chunk(
    program: &Program,
    fn_id: crate::parser::ast::FnId,
    heap: &mut Heap,
    atoms: &mut AtomTable,
    chunks: &mut ChunkArena,
) -> Result<ChunkId, JsError> {
    let _nesting = crate::nesting::start();
    let (arena, strings) = (&program.arena, &program.arena.strings);
    spill::compile_or_spill(heap, atoms, chunks, |heap, atoms, chunks, spill| {
        let mut compiler = Compiler::new(arena, strings, heap, atoms, chunks, spill);
        compiler.compile_root_function(fn_id)
    })
    .map_err(PError::into_inner)
}

/// Compiles one parsed function node with the lazy store attached, deferring when eligible.
/// Mirrors `compile_script_in_vm` so `new Function` keeps 4 KB deferral without a wrapper.
pub(crate) fn compile_function_in_vm(
    program: &Program,
    fn_id: crate::parser::ast::FnId,
    heap: &mut Heap,
    atoms: &mut AtomTable,
    chunks: &mut ChunkArena,
    store: &mut lazy_store::LazyStore,
    script: u32,
) -> Result<ChunkId, JsError> {
    let _nesting = crate::nesting::start();
    store.begin();
    let policy = store.policy;
    let proposals = store.proposals;
    let (arena, strings) = (&program.arena, &program.arena.strings);
    let result = spill::compile_or_spill(heap, atoms, chunks, |heap, atoms, chunks, spill| {
        chunks.body_bytes = chunks.body_bytes.saturating_sub(store.undo_pending());
        let mut compiler = Compiler::new(arena, strings, heap, atoms, chunks, spill);
        compiler.lazy_script = script;
        compiler.lazy_origin = 0;
        compiler.lazy_policy = policy;
        compiler.proposals = proposals;
        compiler.lazy_store = Some(core::mem::take(store));
        compiler.push_func(None, false, false, crate::atom::Atom::INVALID);
        let result = compiler.compile_child_function(fn_id, 0, 0);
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
        && let Some(body) = chunks.get_mut(id).and_then(|chunk| chunk.as_verified_mut())
    {
        body.mark_async();
    }
    Ok(id)
}
