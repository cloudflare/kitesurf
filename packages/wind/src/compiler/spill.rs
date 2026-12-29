// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compiles source that needs more than 255 registers. When the normal compilation runs out, the
//! source is compiled again, and every expression that finds few registers left first moves the
//! live temporaries into wide slots and takes them back afterwards.

use crate::atom::AtomTable;
use crate::compiler::bytecode::ChunkArena;
use crate::compiler::emit::{Compiler, MAX_LOCAL_REG};
use crate::error::ErrorKind;
use crate::heap::Heap;
use crate::parser::PError;
use crate::parser::ast::{ExprId, ExprKind};

pub(crate) const OUT_OF_REGISTERS: &str = "register pressure exceeds 255 registers";
pub(crate) const OUT_OF_LOCALS: &str = "too many local variables in function";

/// Free registers an expression can count on. The largest need of a single node is 19.
const RESERVE: u16 = 32;

/// Runs `compile`, and once more with spilling when it ran out of registers.
pub(super) fn compile_or_spill<T>(
    heap: &mut Heap,
    atoms: &mut AtomTable,
    chunks: &mut ChunkArena,
    mut compile: impl FnMut(&mut Heap, &mut AtomTable, &mut ChunkArena, bool) -> Result<T, PError>,
) -> Result<T, PError> {
    let start = chunks.mark();
    let result = match compile(heap, atoms, chunks, false) {
        Err(error) if error.is_register_limit() => {
            chunks.truncate(start);
            compile(heap, atoms, chunks, true)
        }
        result => result,
    };
    heap.external.set_code_bytes(chunks.page_bytes());
    result
}

/// Error for a register count that no longer fits the 255-register file.
#[cold]
#[inline(never)]
pub(crate) fn out_of_registers() -> PError {
    PError::new(ErrorKind::SyntaxError, OUT_OF_REGISTERS)
}

// Outlines error construction so inlined `alloc_hidden_locals` callers keep one
// branch and no `PError` setup on their hot path.
#[cold]
#[inline(never)]
pub(crate) fn out_of_locals() -> PError {
    PError::new(ErrorKind::InternalError, OUT_OF_LOCALS)
}

/// Error for a call whose argument count no longer fits the 16-bit frame count.
#[cold]
#[inline(never)]
pub(crate) fn too_many_arguments() -> PError {
    PError::new(ErrorKind::SyntaxError, "too many call arguments")
}

/// Converts a checked register count into a `u16` instruction operand.
#[inline]
pub(crate) fn reg_count(count: usize) -> Result<u16, PError> {
    u16::try_from(count).map_err(|_| out_of_registers())
}

/// Converts a checked register index into a `u8` register operand.
#[inline]
pub(crate) fn reg_index(index: usize) -> Result<u8, PError> {
    u8::try_from(index).map_err(|_| out_of_registers())
}

impl Compiler<'_> {
    /// Whether `count` values may sit in registers side by side. Long lists take the path
    /// without a window while spilling, or each item would move all the items before it.
    pub(crate) fn window_allowed(&self, count: usize) -> bool {
        !self.spill || count <= usize::from(RESERVE)
    }

    pub(crate) fn temps_fit(&self, count: usize) -> bool {
        let ctx = self.ctx();
        let used = usize::from(ctx.locals_next) + usize::from(ctx.temp_live);
        self.window_allowed(count)
            && used
                .checked_add(count)
                .is_some_and(|total| total <= usize::from(MAX_LOCAL_REG))
    }

    pub(crate) fn window_fits(&self, dst: u8, after: usize) -> bool {
        let ctx = self.ctx();
        let temp_start = usize::from(ctx.locals_next) + usize::from(ctx.temp_live);
        let needed = if usize::from(dst) + 1 == temp_start {
            temp_start.checked_add(after)
        } else {
            temp_start
                .checked_add(1)
                .and_then(|base| base.checked_add(after))
        };
        self.window_allowed(after)
            && needed.is_some_and(|needed| needed <= usize::from(MAX_LOCAL_REG))
    }

    #[inline]
    pub(super) fn must_spill(&self, expr: ExprId) -> bool {
        self.spill && self.is_crowded() && !self.is_leaf(expr)
    }

    fn is_crowded(&self) -> bool {
        let ctx = self.ctx();
        // One temporary is the result register of the last spill, so moving it frees nothing.
        ctx.temp_live > 1 && ctx.locals_next + ctx.temp_live + RESERVE > MAX_LOCAL_REG
    }

    fn is_leaf(&self, expr: ExprId) -> bool {
        matches!(
            self.arena.expr(expr).kind,
            ExprKind::Identifier(_)
                | ExprKind::Number(_)
                | ExprKind::String(_)
                | ExprKind::Boolean(_)
                | ExprKind::Null
                | ExprKind::This
        )
    }

    #[cold]
    #[inline(never)]
    pub(super) fn compile_expr_spilled(&mut self, expr: ExprId, dst: u8) -> Result<(), PError> {
        let span = self.arena.expr(expr).span;
        let ctx = self.ctx_mut();
        let (locals, live, wide) = (ctx.locals_next, ctx.temp_live, ctx.wide_locals_next);
        // A hidden local taken while temporaries were live makes the count reach too far.
        let end = (locals + live).min(MAX_LOCAL_REG);
        let result_slot = wide.saturating_add(end.saturating_sub(locals));
        if result_slot == u16::MAX {
            return Err(PError::new(ErrorKind::InternalError, OUT_OF_LOCALS));
        }
        ctx.wide_locals_next = result_slot + 1;
        ctx.max_regs = ctx.max_regs.max(result_slot + 1);
        let saved = (locals..end).map(|reg| reg as u8).zip(wide..);
        for (reg, slot) in saved.clone() {
            self.emit_set_wide_local(reg, slot, span);
        }
        self.ctx_mut().temp_live = 0;
        let result = self.alloc_temp(span)?;
        self.compile_expr_to(expr, result)?;
        self.emit_set_wide_local(result, result_slot, span);
        for (reg, slot) in saved {
            self.emit_get_wide_local(reg, slot, span);
        }
        self.emit_get_wide_local(dst, result_slot, span);
        let ctx = self.ctx_mut();
        (ctx.locals_next, ctx.temp_live, ctx.wide_locals_next) = (locals, live, wide);
        Ok(())
    }
}
