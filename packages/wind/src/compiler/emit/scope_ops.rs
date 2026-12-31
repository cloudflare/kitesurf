// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Scope closing, break-target tracking, label binding, and local allocator helpers.

use crate::atom::Atom;
use crate::compiler::bytecode::{ExtOp, NO_FAST_REG, Opcode, encode_abx};
use crate::compiler::emit::{Compiler, MAX_LOCAL_REG};
use crate::error::Span;

impl<'a> Compiler<'a> {
    #[optimize(size)]
    pub(crate) fn emit_scope_close_if_captured(
        &mut self,
        scope_idx: usize,
        start_reg: u8,
        span: Span,
    ) {
        if let Some(frame) = self.ctx().scopes.get(scope_idx)
            && frame
                .owned_bindings()
                .iter()
                .any(|binding| binding.captured)
        {
            let wide_start = u32::from(frame.wide_start);
            self.emit_ext(ExtOp::CloseUpvals, u16::from(start_reg), wide_start, span);
        }
    }

    /// Inserts a `CloseUpvals` at `at`.
    /// Everything that jumps there runs it first.
    #[optimize(size)]
    pub(crate) fn insert_close_upvals_at(
        &mut self,
        at: usize,
        start_reg: u8,
        wide_start: u16,
        span: Span,
    ) {
        let header = encode_abx(Opcode::Ext, ExtOp::CloseUpvals as u8, u16::from(start_reg));
        let f = self.ctx_mut();
        f.insert_word(at, u32::from(wide_start), span);
        f.insert_word(at, header, span);
    }

    /// Emits `CloseUpvals` closing every slot at or above `(locals, wide)`.
    pub(crate) fn close_upvalues_from(&mut self, locals: u16, wide: u16, span: Span) {
        let no_fast = locals >= MAX_LOCAL_REG || locals >= self.ctx().max_regs;
        if no_fast && wide >= self.ctx().wide_locals_next {
            return;
        }
        let fast = if no_fast { NO_FAST_REG } else { locals as u8 };
        self.emit_ext(ExtOp::CloseUpvals, u16::from(fast), u32::from(wide), span);
    }

    /// Records a breakable statement's exit point and the scope depth at its entry.
    pub(crate) fn push_break_target(&mut self, label: Option<Atom>, brk: usize, cont: usize) {
        let depth = self.ctx().scopes.len();
        let f = self.ctx_mut();
        f.break_stack.push((label, brk, cont));
        f.break_depths.push(depth);
    }

    pub(crate) fn pop_break_target(&mut self) {
        let f = self.ctx_mut();
        f.break_stack.pop();
        f.break_depths.pop();
    }

    /// Records every label directly in front of a loop as one break/continue target.
    #[optimize(size)]
    pub(crate) fn push_loop_targets(&mut self, labels: &[Atom], brk: usize, cont: usize) {
        if labels.is_empty() {
            self.push_break_target(None, brk, cont);
        } else {
            for &label in labels {
                self.push_break_target(Some(label), brk, cont);
            }
        }
    }

    /// Pops the break targets recorded by `push_loop_targets`.
    pub(crate) fn pop_loop_targets(&mut self, labels: &[Atom]) {
        for _ in 0..labels.len().max(1) {
            self.pop_break_target();
        }
    }

    /// Closes every scope that a jump to `break_stack[target]` leaves. A closure written after
    /// the jump can exist already when an inner loop repeats, so a scope around such a loop is
    /// closed even if nothing has captured it so far.
    #[optimize(size)]
    pub(crate) fn close_exited_scopes(&mut self, target: usize, span: Span) {
        let ctx = self.ctx();
        let Some(&depth) = ctx.break_depths.get(target) else {
            return;
        };
        let inner_loop_depth = ctx.break_stack[target + 1..]
            .iter()
            .zip(&ctx.break_depths[target + 1..])
            .filter(|((_, _, cont), _)| *cont != usize::MAX)
            .map(|(_, depth)| *depth)
            .max()
            .unwrap_or(0);
        let Some((_, frame)) = ctx
            .scopes
            .iter()
            .enumerate()
            .skip(depth)
            .find(|(index, frame)| {
                frame
                    .owned_bindings()
                    .iter()
                    .any(|binding| binding.captured)
                    || (*index < inner_loop_depth && !frame.is_empty())
            })
        else {
            return;
        };
        let (reg, wide) = (frame.start_reg, frame.wide_start);
        self.emit_ext(ExtOp::CloseUpvals, u16::from(reg), u32::from(wide), span);
    }

    /// Restores the local allocators after a statement.
    pub(crate) fn restore_locals(&mut self, locals: u16, wide: u16) {
        let f = self.ctx_mut();
        f.locals_next = locals;
        f.wide_locals_next = wide;
    }

    pub(crate) fn new_label(&mut self) -> usize {
        let f = self.ctx_mut();
        f.labels.push(None);
        f.labels.len() - 1
    }

    #[optimize(size)]
    pub(crate) fn bind_label(&mut self, label: usize) -> usize {
        let pos = self.ctx().code.len();
        if let Some(slot) = self.ctx_mut().labels.get_mut(label) {
            *slot = Some(pos);
        }
        self.ctx_mut().last_label = Some(pos);
        self.ctx_mut().checked_upval_tdz = 0;
        pos
    }
}
