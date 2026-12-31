// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The tables that only the compiler needs. One function after the other fills the same ones,
//! because otherwise each would allocate them and grow them step by step.

use alloc::boxed::Box;
use alloc::vec::Vec;

use super::FuncCtx;
use crate::atom::Atom;
use crate::compiler::buffers::BufferPool;
use crate::compiler::bytecode::entry;
use crate::compiler::bytecode::{ChunkBody, ChunkFlags, ExceptionHandler, VerifiedChunkBody};
use crate::compiler::scope::ScopeFrame;
use crate::error::ErrorKind;
use crate::parser::LazyRefs;
use crate::parser::PError as JsError;
use crate::parser::ast::AstArena;
use crate::value::ChunkId;

/// Emptying a hash table takes as long as it is large. After a huge function, every small one
/// would pay for that, so tables with more entries than this are given up.
const MAX_KEPT: usize = 4096;
const SPARE_FUNCS_CAP: usize = 3;

impl FuncCtx {
    pub(super) fn is_worth_keeping(&self) -> bool {
        self.const_map.capacity().max(self.atom_map.capacity()) <= MAX_KEPT
            && self.name_consts.capacity() <= 64
            && self.const_regs.capacity() <= 64
            && self.ic_shared_map.capacity() <= 256
            && self.labels.capacity() <= 1024
            && self.fixups.capacity() <= 1024
            && self.scopes.capacity() <= 16
            && self.handlers_pending.capacity() <= 16
            && self.yield_cleanups.capacity() <= 16
            && self.eval.eval_vars.capacity() <= 16
    }

    pub(crate) fn drop_tables(&mut self) {
        self.const_map = Default::default();
        self.atom_map = Default::default();
        self.name_consts = Default::default();
        self.ic_shared_map = Default::default();
        self.const_regs = Default::default();
        self.upvalue_cache = Default::default();
        self.dynamic_scopes = Default::default();
        self.handlers_pending = Vec::new();
        self.yield_cleanups = Vec::new();
        self.labels = Default::default();
        self.fixups = Default::default();
        self.scopes = Default::default();
        self.eval.eval_vars = Vec::new();
        self.break_stack = Default::default();
        self.break_depths = Default::default();
    }

    pub(super) fn clear_for_reuse(&mut self) {
        if !self.const_map.is_empty() {
            self.const_map.clear();
        }
        if !self.atom_map.is_empty() {
            self.atom_map.clear();
        }
        if !self.name_consts.is_empty() {
            self.name_consts.clear();
        }
        if !self.upvalue_cache.is_empty() {
            self.upvalue_cache.clear();
        }
        if !self.dynamic_scopes.is_empty() {
            self.dynamic_scopes.clear();
        }
        if !self.handlers_pending.is_empty() {
            self.handlers_pending.clear();
        }
        if !self.yield_cleanups.is_empty() {
            self.yield_cleanups.clear();
        }
        if !self.labels.is_empty() {
            self.labels.clear();
        }
        if !self.fixups.is_empty() {
            self.fixups.clear();
        }
        if self.scopes.len() > 1 {
            self.scopes.truncate(1);
        }
        if let Some(root) = self.scopes.first_mut() {
            root.reset_for_reuse(0, crate::compiler::bytecode::WIDE_SLOT_BASE);
        }
        if !self.eval.eval_vars.is_empty() {
            self.eval.eval_vars.clear();
        }
        if !self.break_stack.is_empty() {
            self.break_stack.clear();
        }
        if !self.break_depths.is_empty() {
            self.break_depths.clear();
        }
        if !self.const_regs.is_empty() {
            self.const_regs.clear();
        }
        self.ic_shared_mask = 0;
        if !self.ic_shared_map.is_empty() {
            self.ic_shared_map.clear();
        }
    }

    #[optimize(size)]
    pub(super) fn reset_for_reuse(&mut self, parent: Option<usize>, strict: bool, name: Atom) {
        let FuncCtx {
            parent: ctx_parent,
            strict: ctx_strict,
            code,
            spans,
            consts,
            const_map,
            chunk_atoms,
            atom_map,
            name_consts,
            ic_atoms,
            literal_ics,
            ic_shared_mask,
            ic_shared_map,
            ancestor_has_dynamic,
            has_shared_scopes,
            upvalues,
            upvalue_cache,
            dynamic_scopes,
            handlers_pending,
            yield_cleanups,
            child_chunks,
            const_arrays,
            class_defs,
            labels,
            last_op,
            last_label,
            fixups,
            locals_next,
            wide_locals_next,
            temp_live,
            max_regs,
            scopes,
            func_scope,
            locals,
            name: ctx_name,
            flags,
            scan_bits,
            param_count,
            kept_arguments,
            arguments_length_reg,
            virtual_rest,
            eval,
            body,
            source_span,
            body_label,
            expected_slots,
            ctor_samples,
            break_stack,
            break_depths,
            capture_events,
            const_regs,
            const_scan_done,
            class_init,
            super_call,
            init_fields,
            checks_uninitialized_this,
            this_initialized,
            prove_this_initialized,
            steps_before_jump,
            tail_append_reg,
            string_inited_regs,
            checked_upval_tdz,
        } = self;
        *ctx_parent = parent;
        *ctx_strict = strict;
        debug_assert!(code.is_empty() && code.capacity() == 0);
        debug_assert!(spans.len() == 0);
        debug_assert!(consts.is_empty() && consts.capacity() == 0);
        debug_assert!(const_map.is_empty());
        debug_assert!(chunk_atoms.is_empty() && chunk_atoms.capacity() == 0);
        debug_assert!(atom_map.is_empty());
        debug_assert!(name_consts.is_empty());
        debug_assert!(ic_atoms.is_empty() && ic_atoms.capacity() == 0);
        *literal_ics = [0; 4];
        *ic_shared_mask = 0;
        debug_assert!(ic_shared_map.is_empty());
        *ancestor_has_dynamic = false;
        *has_shared_scopes = false;
        debug_assert!(upvalues.is_empty() && upvalues.capacity() == 0);
        debug_assert!(upvalue_cache.is_empty());
        debug_assert!(dynamic_scopes.is_empty());
        debug_assert!(handlers_pending.is_empty());
        debug_assert!(yield_cleanups.is_empty());
        debug_assert!(child_chunks.is_empty() && child_chunks.capacity() == 0);
        debug_assert!(const_arrays.is_empty() && const_arrays.capacity() == 0);
        debug_assert!(class_defs.is_empty() && class_defs.capacity() == 0);
        debug_assert!(labels.is_empty());
        *last_op = None;
        *last_label = None;
        debug_assert!(fixups.is_empty());
        *locals_next = 1;
        *wide_locals_next = crate::compiler::bytecode::WIDE_SLOT_BASE;
        *temp_live = 0;
        *max_regs = 1;
        debug_assert!(scopes.len() <= 1 && scopes.first().is_none_or(|s| s.is_empty()));
        *func_scope = 0;
        *locals = Default::default();
        *ctx_name = name;
        *flags = 0;
        *scan_bits = 0;
        *param_count = 0;
        *kept_arguments = 0;
        *arguments_length_reg = None;
        *virtual_rest = None;
        eval.in_params = false;
        debug_assert!(eval.eval_vars.is_empty());
        eval.eval_script = None;
        *body = crate::parser::ast::Range::EMPTY;
        *source_span = crate::error::Span::default();
        *body_label = None;
        *expected_slots = 0;
        *ctor_samples = 0;
        debug_assert!(break_stack.is_empty());
        debug_assert!(break_depths.is_empty());
        *capture_events = 0;
        debug_assert!(const_regs.is_empty());
        *const_scan_done = false;
        *class_init = false;
        *super_call = false;
        *init_fields = false;
        *checks_uninitialized_this = false;
        *this_initialized = false;
        *prove_this_initialized = false;
        *steps_before_jump = false;
        *tail_append_reg = None;
        *string_inited_regs = [0; 4];
        *checked_upval_tdz = 0;
    }
}

#[cold]
#[inline(never)]
fn missing_active_func() -> ! {
    panic!("missing active compiler frame")
}

#[derive(Default)]
pub(crate) struct FuncStack {
    active: Option<Box<FuncCtx>>,
    #[allow(clippy::vec_box)]
    parents: Vec<Box<FuncCtx>>,
}

impl FuncStack {
    #[inline(always)]
    pub(crate) fn len(&self) -> usize {
        self.parents.len() + usize::from(self.active.is_some())
    }

    #[inline(always)]
    pub(crate) fn top(&self) -> &FuncCtx {
        match self.active.as_deref() {
            Some(ctx) => ctx,
            None => missing_active_func(),
        }
    }

    #[inline(always)]
    pub(crate) fn top_mut(&mut self) -> &mut FuncCtx {
        match self.active.as_deref_mut() {
            Some(ctx) => ctx,
            None => missing_active_func(),
        }
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &FuncCtx> {
        self.parents
            .iter()
            .map(|ctx| &**ctx)
            .chain(self.active.as_deref())
    }

    #[inline]
    pub(crate) fn get(&self, index: usize) -> Option<&FuncCtx> {
        let top = self.parents.len();
        if index == top {
            return self.active.as_deref();
        }
        self.parents.get(index).map(|b| &**b)
    }

    #[inline]
    pub(crate) fn get_mut(&mut self, index: usize) -> Option<&mut FuncCtx> {
        let top = self.parents.len();
        if index == top {
            return self.active.as_deref_mut();
        }
        self.parents.get_mut(index).map(|b| &mut **b)
    }

    #[inline]
    pub(crate) fn push(&mut self, ctx: Box<FuncCtx>) {
        if let Some(prev) = self.active.replace(ctx) {
            self.parents.push(prev);
        }
    }

    #[inline]
    pub(crate) fn pop(&mut self) -> Option<Box<FuncCtx>> {
        let top = self.active.take()?;
        self.active = self.parents.pop();
        Some(top)
    }

    pub(crate) fn truncate(&mut self, new_len: usize) {
        if new_len == 0 {
            self.active = None;
            self.parents.clear();
            return;
        }
        if new_len < self.len() {
            self.parents.truncate(new_len);
            self.active = self.parents.pop();
        }
    }

    pub(crate) fn clear(&mut self) {
        self.active = None;
        self.parents.clear();
    }

    pub(crate) fn trim_for_reuse(&mut self) {
        self.clear();
        if self.parents.capacity() > 8 {
            self.parents = Vec::new();
        }
    }
}

impl core::ops::Index<usize> for FuncStack {
    type Output = FuncCtx;

    #[inline]
    fn index(&self, index: usize) -> &FuncCtx {
        let top = self.parents.len();
        if index == top {
            return self.top();
        }
        &self.parents[index]
    }
}

impl core::ops::IndexMut<usize> for FuncStack {
    #[inline]
    fn index_mut(&mut self, index: usize) -> &mut FuncCtx {
        let top = self.parents.len();
        if index == top {
            return self.top_mut();
        }
        &mut self.parents[index]
    }
}

#[derive(Default)]
pub(crate) struct CompilerScratch {
    pub(crate) funcs: FuncStack,
    pub(crate) buffers: BufferPool,
    #[allow(clippy::vec_box)]
    pub(crate) spare_funcs: Vec<Box<FuncCtx>>,
    pub(crate) scratch_jump: Vec<bool>,
    pub(crate) ast_arena: Option<AstArena>,
    pub(crate) lazy_refs: Option<Box<LazyRefs>>,
}

impl CompilerScratch {
    pub(crate) fn seed_low_heap(&mut self) {
        let mut shells = Vec::with_capacity(3);
        for _ in 0..3 {
            shells.push(Box::new(FuncCtx::new(None, false, false, Atom::INVALID)));
        }
        self.spare_funcs = shells;
        self.ast_arena = Some(AstArena::new());
    }

    pub(crate) fn clear_on_sweep(&mut self) {
        self.funcs.clear();
        self.buffers = BufferPool::default();
        self.scratch_jump.clear();
        if let Some(arena) = self.ast_arena.as_mut() {
            arena.drop_lists();
        }
        self.lazy_refs = None;
        for ctx in &mut self.spare_funcs {
            ctx.drop_tables();
        }
    }
}

#[derive(Default)]
pub(crate) struct ScratchSlot(pub(crate) Option<Box<CompilerScratch>>);

impl Clone for ScratchSlot {
    fn clone(&self) -> Self {
        Self(None)
    }
}

impl core::fmt::Debug for ScratchSlot {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("ScratchSlot")
    }
}

impl Drop for super::Compiler<'_> {
    fn drop(&mut self) {
        let hint = crate::platform::cell_table_addr();
        while let Some(mut ctx) = self.funcs.pop() {
            self.buffers.take_back(&mut ctx);
            if self.spare_funcs.len() < SPARE_FUNCS_CAP
                && (hint == 0 || (&*ctx as *const FuncCtx as usize) < hint)
                && ctx.is_worth_keeping()
            {
                ctx.consts = Vec::new();
                ctx.chunk_atoms = Vec::new();
                ctx.upvalues = Vec::new();
                ctx.child_chunks = Vec::new();
                ctx.const_arrays = Vec::new();
                ctx.class_defs = Vec::new();
                ctx.clear_for_reuse();
                if self.spare_funcs.capacity() == 0 {
                    self.spare_funcs.reserve_exact(SPARE_FUNCS_CAP);
                }
                self.spare_funcs.push(ctx);
            }
        }
        let funcs = core::mem::take(&mut self.funcs);
        let buffers = core::mem::take(&mut self.buffers);
        let spare_funcs = core::mem::take(&mut self.spare_funcs);
        let scratch_jump = core::mem::take(&mut self.scratch_jump);
        self.chunks
            .return_compiler_scratch(funcs, buffers, spare_funcs, scratch_jump);
    }
}

impl super::Compiler<'_> {
    pub(crate) fn init_root_scope(&mut self, start_reg: u8) -> usize {
        self.invalidate_snapshot(self.cur);
        let f = self.ctx_mut();
        let wide = f.wide_locals_next;
        if let Some(root) = f.scopes.first_mut() {
            root.reset_for_reuse(start_reg, wide);
        } else {
            f.scopes.push(ScopeFrame::new(start_reg, wide));
        }
        0
    }

    /// Compiles a script body starting from a global/root chunk.
    #[optimize(size)]
    pub(crate) fn finalize_current(&mut self) -> Result<ChunkId, JsError> {
        let mut f = self.funcs.pop().ok_or_else(|| {
            JsError::new(ErrorKind::InternalError, "missing active compiler frame")
        })?;
        self.snapshot_cache.truncate(self.funcs.len());
        if !f.fixups.is_empty() {
            crate::compiler::resolve_jumps(&mut f)?;
        }
        let max_regs = f.max_regs.max(1);
        let body_start = match f.body_label {
            Some(label) => crate::compiler::label_pos(&f, label)? as u32,
            None => 0,
        };
        let finished = self.buffers.finish(&mut f);
        let consts = core::mem::take(&mut f.consts);
        let chunk_atoms = core::mem::take(&mut f.chunk_atoms);
        let upvalues = core::mem::take(&mut f.upvalues);
        let child_chunks = core::mem::take(&mut f.child_chunks);
        let const_arrays = core::mem::take(&mut f.const_arrays);
        let class_defs = core::mem::take(&mut f.class_defs);
        let cold = if !chunk_atoms.is_empty()
            || !f.handlers_pending.is_empty()
            || !child_chunks.is_empty()
            || !const_arrays.is_empty()
            || !finished.span_index.is_empty()
            || body_start != 0
        {
            let mut handlers = Vec::with_capacity(f.handlers_pending.len());
            for pending in &f.handlers_pending {
                let try_start = crate::compiler::label_pos(&f, pending.try_start)? as u32;
                let try_end = crate::compiler::label_pos(&f, pending.try_end)? as u32;
                let handler_pc = crate::compiler::label_pos(&f, pending.handler)? as u32;
                handlers.push(ExceptionHandler {
                    try_start,
                    try_end,
                    handler_pc,
                    catch_reg: pending.catch_reg,
                    is_finally: pending.is_finally,
                });
            }
            ChunkBody::pack_cold(
                chunk_atoms,
                handlers.into_boxed_slice(),
                child_chunks,
                const_arrays.into_boxed_slice(),
                finished.span_index,
                body_start,
            )
        } else {
            None
        };
        let mut body = ChunkBody {
            name: f.name,
            inferred_name: Atom::INVALID,
            flags: ChunkFlags(f.flags),
            param_count: f.param_count,
            length: f.param_count,
            max_regs,
            code: finished.code,
            consts,
            ics: Box::default(),
            ic_atoms: finished.ic_atoms,
            pics: Box::default(),
            upvalues,
            spans: finished.spans,
            source_span: f.source_span,
            cold,
            expected_slots: f.expected_slots,
            ctor_samples: f.ctor_samples,
            source_id: 0,
        };
        if !class_defs.is_empty() {
            body.set_class_defs(class_defs.into_boxed_slice());
        }
        if f.steps_before_jump {
            crate::compiler::bytecode::fuse::fuse_superinstructions(
                &mut body,
                &mut self.scratch_jump,
            );
        }
        body.flags.0 |= entry::flags_from_scan(f.scan_bits);
        let body = VerifiedChunkBody::verify_inner(body)?;
        debug_assert_eq!(entry::scan_code(&body.code), Some(f.scan_bits));
        let parent = f.parent;
        let hint = crate::platform::cell_table_addr();
        if self.spare_funcs.len() < SPARE_FUNCS_CAP
            && (hint == 0 || (&*f as *const FuncCtx as usize) < hint)
            && f.is_worth_keeping()
        {
            f.clear_for_reuse();
            if self.spare_funcs.capacity() == 0 {
                self.spare_funcs.reserve_exact(SPARE_FUNCS_CAP);
            }
            self.spare_funcs.push(f);
        }
        self.cur = parent.unwrap_or(0);
        Ok(self.chunks.push(body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Engine;

    #[test]
    fn func_stack_push_pop_truncate_and_lazy_with_snapshot() {
        let mut stack = FuncStack::default();
        for name in [1u32, 2, 3] {
            stack.push(Box::new(FuncCtx::new(None, false, false, Atom(name))));
        }
        assert_eq!(stack.len(), 3);
        assert_eq!(stack.top().name, Atom(3));
        for (index, expected) in [1u32, 2, 3].into_iter().enumerate() {
            assert_eq!(stack.get(index).map(|ctx| ctx.name), Some(Atom(expected)));
        }
        stack.truncate(2);
        assert_eq!(stack.len(), 2);
        assert_eq!(stack.top().name, Atom(2));
        let popped = stack.pop().expect("top");
        assert_eq!(popped.name, Atom(2));
        assert_eq!(stack.top().name, Atom(1));
        stack.truncate(0);
        assert_eq!(stack.len(), 0);
        assert!(stack.get(0).is_none());

        let source = r#"function run(o) {
  let y = 10;
  with (o) {
    const inner = function(z) {
      let a = x + y + z;
      return a;
    };
    return inner(2);
  }
}
[run({ x: 30 }), run({ x: 100 })].join(",")"#;
        for lazy in [false, true] {
            let mut engine = Engine::new().expect("engine");
            if lazy {
                engine.realm_mut().vm.enable_lazy_compilation_forced();
            }
            let result = engine.eval_script(source).expect("with closure");
            assert_eq!(result, "42,112", "lazy: {lazy}");
        }
    }
}
