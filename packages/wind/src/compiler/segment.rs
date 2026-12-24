// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Prologue/body buffer merging.

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::{
    decode_a, decode_b, decode_bx, decode_c, decode_op, encode_abc, Opcode, WIDE_SLOT_BASE,
};
use crate::compiler::emit::{Fixup, FuncCtx, PendingHandler};
use crate::compiler::scope::ScopeFrame;
use crate::compiler::stmt::YieldCleanup;
use crate::error::{ErrorKind, Span};
use crate::parser::PError as JsError;

/// The relocatable part of a `FuncCtx`. Tables are shared and never moved.
pub(crate) struct FuncBuf {
    pub code: Vec<u32>,
    pub spans: Vec<Span>,
    pub labels: SmallVec<[Option<usize>; 8]>,
    pub fixups: SmallVec<[Fixup; 8]>,
    pub handlers_pending: Vec<PendingHandler>,
    pub yield_cleanups: Vec<YieldCleanup>,
    pub break_stack: SmallVec<[(Option<Atom>, usize, usize); 4]>,
    pub break_depths: SmallVec<[usize; 4]>,
    pub body_label: Option<usize>,
    pub last_op: Option<usize>,
    pub last_label: Option<usize>,
    pub scopes: SmallVec<[ScopeFrame; 1]>,
    pub func_scope: usize,
    pub locals_next: u16,
    pub wide_locals_next: u16,
    pub temp_live: u16,
    pub max_regs: u16,
    pub capture_events: u32,
    pub steps_before_jump: bool,
    /// Leading scopes inherited from the buffer this one was cut from.
    pub base_depth: usize,
}

/// Moves the relocatable state out of `ctx` and resets it for the next segment.
pub(crate) fn take_buf(ctx: &mut FuncCtx) -> FuncBuf {
    let buf = FuncBuf {
        code: core::mem::take(&mut ctx.code),
        spans: core::mem::take(&mut ctx.spans),
        labels: core::mem::take(&mut ctx.labels),
        fixups: core::mem::take(&mut ctx.fixups),
        handlers_pending: core::mem::take(&mut ctx.handlers_pending),
        yield_cleanups: core::mem::take(&mut ctx.yield_cleanups),
        break_stack: core::mem::take(&mut ctx.break_stack),
        break_depths: core::mem::take(&mut ctx.break_depths),
        body_label: ctx.body_label.take(),
        last_op: ctx.last_op.take(),
        last_label: ctx.last_label.take(),
        scopes: core::mem::take(&mut ctx.scopes),
        func_scope: ctx.func_scope,
        locals_next: ctx.locals_next,
        wide_locals_next: ctx.wide_locals_next,
        temp_live: ctx.temp_live,
        max_regs: ctx.max_regs,
        capture_events: core::mem::take(&mut ctx.capture_events),
        steps_before_jump: core::mem::take(&mut ctx.steps_before_jump),
        base_depth: 0,
    };
    ctx.func_scope = 0;
    ctx.locals_next = 1;
    ctx.wide_locals_next = WIDE_SLOT_BASE;
    ctx.temp_live = 0;
    ctx.max_regs = 1;
    buf
}

/// Moves only the code-side state out of `ctx` for a split prologue.
/// Scopes, register counters and the function scope stay in `ctx` so the body
/// compiles against every prologue binding and register allocation.
pub(crate) fn take_prologue_buf(ctx: &mut FuncCtx) -> FuncBuf {
    FuncBuf {
        code: core::mem::take(&mut ctx.code),
        spans: core::mem::take(&mut ctx.spans),
        labels: core::mem::take(&mut ctx.labels),
        fixups: core::mem::take(&mut ctx.fixups),
        handlers_pending: core::mem::take(&mut ctx.handlers_pending),
        yield_cleanups: core::mem::take(&mut ctx.yield_cleanups),
        break_stack: core::mem::take(&mut ctx.break_stack),
        break_depths: core::mem::take(&mut ctx.break_depths),
        body_label: ctx.body_label.take(),
        last_op: ctx.last_op.take(),
        last_label: ctx.last_label.take(),
        scopes: SmallVec::new(),
        func_scope: ctx.func_scope,
        locals_next: ctx.locals_next,
        wide_locals_next: ctx.wide_locals_next,
        temp_live: ctx.temp_live,
        max_regs: ctx.max_regs,
        capture_events: core::mem::take(&mut ctx.capture_events),
        steps_before_jump: core::mem::take(&mut ctx.steps_before_jump),
        base_depth: 0,
    }
}

/// Captures the body segment, recording how many leading scopes it inherited.
pub(crate) fn finish_body_buf(ctx: &mut FuncCtx, base_depth: usize) -> FuncBuf {
    let mut buf = take_buf(ctx);
    buf.base_depth = base_depth;
    buf
}

/// Puts a buffer back into a `FuncCtx` whose tables are already in place.
pub(crate) fn put_buf(ctx: &mut FuncCtx, buf: FuncBuf) {
    ctx.code = buf.code;
    ctx.spans = buf.spans;
    ctx.labels = buf.labels;
    ctx.fixups = buf.fixups;
    ctx.handlers_pending = buf.handlers_pending;
    ctx.yield_cleanups = buf.yield_cleanups;
    ctx.break_stack = buf.break_stack;
    ctx.break_depths = buf.break_depths;
    ctx.body_label = buf.body_label;
    ctx.last_op = buf.last_op;
    ctx.last_label = buf.last_label;
    ctx.scopes = buf.scopes;
    ctx.func_scope = buf.func_scope;
    ctx.locals_next = buf.locals_next;
    ctx.wide_locals_next = buf.wide_locals_next;
    ctx.temp_live = buf.temp_live;
    ctx.max_regs = buf.max_regs;
    ctx.capture_events = buf.capture_events;
    ctx.steps_before_jump = buf.steps_before_jump;
}

/// Reports why two segments cannot be merged.
pub(crate) fn check_mergeable(prologue: &FuncBuf, body: &FuncBuf) -> Result<(), JsError> {
    if prologue.temp_live != 0 || body.temp_live != 0 {
        return Err(JsError::new(
            ErrorKind::InternalError,
            "live temporaries at merge",
        ));
    }
    if prologue.spans.len() != prologue.code.len() || body.spans.len() != body.code.len() {
        return Err(JsError::new(
            ErrorKind::InternalError,
            "segment spans mismatch",
        ));
    }
    if prologue.base_depth > prologue.scopes.len() || body.base_depth > body.scopes.len() {
        return Err(JsError::new(
            ErrorKind::InternalError,
            "base depth exceeds scopes",
        ));
    }
    Ok(())
}

fn relocate_body_pcs(body: &mut FuncBuf, code_shift: usize) {
    for pos in body.labels.iter_mut().flatten() {
        *pos += code_shift;
    }
    for fixup in &mut body.fixups {
        fixup.pc += code_shift;
    }
    if let Some(op) = &mut body.last_op {
        *op += code_shift;
    }
    if let Some(label) = &mut body.last_label {
        *label += code_shift;
    }
}

fn relocate_body_labels(body: &mut FuncBuf, label_shift: usize) {
    for fixup in &mut body.fixups {
        fixup.label += label_shift;
    }
    for handler in &mut body.handlers_pending {
        handler.try_start += label_shift;
        handler.try_end += label_shift;
        handler.handler += label_shift;
    }
    for (_, brk, cont) in &mut body.break_stack {
        if *brk != usize::MAX {
            *brk += label_shift;
        }
        if *cont != usize::MAX {
            *cont += label_shift;
        }
    }
    if let Some(label) = &mut body.body_label {
        *label += label_shift;
    }
    for cleanup in &mut body.yield_cleanups {
        if let YieldCleanup::Finally { label, .. } = cleanup {
            *label += label_shift;
        }
    }
}

/// Moves the scopes a split body inherited from its prologue into the prologue.
pub(crate) fn split_inherited_scopes(prologue: &mut FuncBuf, body: &mut FuncBuf) {
    let base_depth = body.base_depth;
    if base_depth == 0 {
        return;
    }
    for frame in body.scopes.drain(..base_depth) {
        prologue.scopes.push(frame);
    }
    body.base_depth = 0;
    for depth in &mut body.break_depths {
        *depth = depth.saturating_sub(base_depth);
    }
    let own_len = body.scopes.len();
    body.func_scope = match body.func_scope.checked_sub(base_depth) {
        Some(index) if index < own_len => index,
        _ => {
            if body.func_scope < base_depth {
                prologue.func_scope = body.func_scope;
            }
            usize::MAX
        }
    };
}

fn fuse_load_prim_seam(prologue: &mut FuncBuf, body: &mut FuncBuf) -> bool {
    let seam_pc = prologue.code.len();
    if seam_pc == 0
        || prologue.last_op != Some(seam_pc - 1)
        || prologue.last_label == Some(seam_pc)
        || body.code.is_empty()
        || body.labels.contains(&Some(0))
    {
        return false;
    }
    let prev_word = prologue.code[seam_pc - 1];
    let first_word = body.code[0];
    if decode_op(first_word) != Opcode::LoadPrim {
        return false;
    }
    let first_reg = decode_a(first_word);
    let prim = decode_bx(first_word);
    let (count, first) = match decode_op(prev_word) {
        Opcode::LoadPrim if decode_bx(prev_word) == prim => (1, decode_a(prev_word)),
        Opcode::LoadPrims if u16::from(decode_c(prev_word)) == prim => {
            (decode_b(prev_word), decode_a(prev_word))
        }
        _ => return false,
    };
    if first.checked_add(count) != Some(first_reg) {
        return false;
    }
    prologue.code[seam_pc - 1] = encode_abc(Opcode::LoadPrims, first, count + 1, prim as u8);
    body.code.drain(..1);
    body.spans.drain(..1);
    true
}

fn prologue_owner(prologue: &FuncBuf) -> Option<usize> {
    let mut bindings = prologue
        .scopes
        .iter()
        .flat_map(|frame| frame.bindings.iter());
    bindings.next().map(|binding| binding.owner)
}

const LARGE_SPAN_BYTES: usize = 256 * 1024;

/// Prepends small prologue spans into a large body span buffer in place instead of allocating a
/// second multi-megabyte copy in low-heap holes needed by the finalized bytecode and span table.
fn merge_spans(mut prologue: Vec<Span>, mut body: Vec<Span>) -> Vec<Span> {
    let body_bytes = body.capacity().saturating_mul(size_of::<Span>());
    if body_bytes >= LARGE_SPAN_BYTES && body.len() > prologue.len() {
        let shift = prologue.len();
        let body_len = body.len();
        body.reserve_exact(shift);
        body.resize(body_len + shift, Span::default());
        body.copy_within(0..body_len, shift);
        body[..shift].copy_from_slice(&prologue);
        return body;
    }
    prologue.extend(body);
    prologue
}

/// Concatenates a prologue buffer and a body buffer with exact relocations.
/// PCs, label indices, scope depths and registers move; jump deltas stay for
/// `resolve_jumps` to recompute from the relocated labels.
#[optimize(size)]
pub(crate) fn merge_prologue_and_body(mut prologue: FuncBuf, mut body: FuncBuf) -> FuncBuf {
    debug_assert!(check_mergeable(&prologue, &body).is_ok());
    let fused = fuse_load_prim_seam(&mut prologue, &mut body);
    let code_shift = prologue.code.len() - usize::from(fused);
    let label_shift = prologue.labels.len();
    let scope_shift = prologue.scopes.len().saturating_sub(prologue.base_depth);
    relocate_body_pcs(&mut body, code_shift);
    relocate_body_labels(&mut body, label_shift);
    for depth in &mut body.break_depths {
        *depth += scope_shift;
    }
    let merged_func_scope =
        if body.func_scope >= body.base_depth && body.func_scope < body.scopes.len() {
            body.func_scope + scope_shift
        } else {
            prologue.func_scope
        };
    let owner = prologue_owner(&prologue);
    body.scopes.drain(..body.base_depth);
    if let Some(owner) = owner {
        for frame in &mut body.scopes {
            for binding in &mut frame.bindings {
                binding.owner = owner;
            }
        }
    }
    let last = prologue.code.last().copied().map(decode_op);
    let first = body.code.first().copied().map(decode_op);
    let seam_step = matches!(
        (last, first),
        (
            Some(Opcode::AddIntImm | Opcode::UpdateNumeric),
            Some(Opcode::Jmp)
        )
    );
    prologue.steps_before_jump |= body.steps_before_jump || seam_step;
    prologue.capture_events += body.capture_events;
    prologue.locals_next = prologue.locals_next.max(body.locals_next);
    prologue.wide_locals_next = prologue.wide_locals_next.max(body.wide_locals_next);
    prologue.max_regs = prologue.max_regs.max(body.max_regs);
    prologue.func_scope = merged_func_scope;
    prologue.body_label = body.body_label.or(prologue.body_label);
    prologue.last_op = body.last_op.or(prologue.last_op);
    prologue.last_label = body.last_label.or(prologue.last_label);
    prologue.code.extend(body.code);
    prologue.spans = merge_spans(prologue.spans, body.spans);
    prologue.labels.extend(body.labels);
    prologue.fixups.extend(body.fixups);
    prologue.handlers_pending.extend(body.handlers_pending);
    prologue.yield_cleanups.extend(body.yield_cleanups);
    prologue.break_stack.extend(body.break_stack);
    prologue.break_depths.extend(body.break_depths);
    prologue.scopes.extend(body.scopes);
    prologue
}

#[cfg(test)]
#[path = "segment_tests.rs"]
mod tests;
