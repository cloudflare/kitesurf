// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The tables that only the compiler needs. One function after the other fills the same ones,
//! because otherwise each would allocate them and grow them step by step.

use super::FuncCtx;
use crate::atom::Atom;
use crate::compiler::buffers::BufferPool;
use crate::compiler::bytecode::entry;
use crate::compiler::bytecode::{ChunkBody, ChunkFlags, ExceptionHandler, SpanWriter};
use crate::compiler::verify::verify_chunk_inner;
use crate::error::ErrorKind;
use crate::parser::LazyRefs;
use crate::parser::PError as JsError;
use crate::parser::ast::AstArena;
use crate::value::ChunkId;

/// Emptying a hash table takes as long as it is large. After a huge function, every small one
/// would pay for that, so tables with more entries than this are given up.
const MAX_KEPT: usize = 4096;

impl FuncCtx {
    pub(super) fn is_worth_keeping(&self) -> bool {
        self.const_map.capacity().max(self.atom_map.capacity()) <= MAX_KEPT
            && self.name_consts.capacity() <= 64
            && self.const_regs.capacity() <= 64
            && self.labels.capacity() <= 1024
            && self.fixups.capacity() <= 1024
            && self.scopes.capacity() <= 16
            && self.handlers_pending.capacity() <= 16
            && self.yield_cleanups.capacity() <= 16
            && self.eval.eval_vars.capacity() <= 16
    }

    pub(super) fn clear_for_reuse(&mut self) {
        self.const_map.clear();
        self.atom_map.clear();
        self.name_consts.clear();
        self.upvalue_cache.clear();
        self.dynamic_scopes.clear();
        self.handlers_pending.clear();
        self.yield_cleanups.clear();
        self.labels.clear();
        self.fixups.clear();
        self.scopes.clear();
        self.eval.eval_vars.clear();
        self.break_stack.clear();
        self.break_depths.clear();
        self.const_regs.clear();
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
            upvalues,
            upvalue_cache,
            dynamic_scopes,
            handlers_pending,
            yield_cleanups,
            child_chunks,
            const_arrays,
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
            text_span,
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
            checks_uninitialized_this,
            this_initialized,
            prove_this_initialized,
            steps_before_jump,
            tail_append_reg,
            string_inited_regs,
        } = self;
        *ctx_parent = parent;
        *ctx_strict = strict;
        debug_assert!(code.is_empty());
        *code = Vec::new();
        debug_assert!(spans.len() == 0);
        *spans = SpanWriter::new();
        debug_assert!(consts.is_empty());
        *consts = Vec::new();
        const_map.clear();
        debug_assert!(chunk_atoms.is_empty());
        *chunk_atoms = Vec::new();
        atom_map.clear();
        name_consts.clear();
        debug_assert!(ic_atoms.is_empty());
        *ic_atoms = Vec::new();
        *literal_ics = [0; 4];
        debug_assert!(upvalues.is_empty());
        *upvalues = Vec::new();
        upvalue_cache.clear();
        dynamic_scopes.clear();
        handlers_pending.clear();
        yield_cleanups.clear();
        debug_assert!(child_chunks.is_empty());
        *child_chunks = Vec::new();
        debug_assert!(const_arrays.is_empty());
        *const_arrays = Vec::new();
        labels.clear();
        *last_op = None;
        *last_label = None;
        fixups.clear();
        *locals_next = 1;
        *wide_locals_next = crate::compiler::bytecode::WIDE_SLOT_BASE;
        *temp_live = 0;
        *max_regs = 1;
        scopes.clear();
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
        eval.eval_vars.clear();
        eval.eval_script = None;
        *body = crate::parser::ast::Range::EMPTY;
        *source_span = crate::error::Span::default();
        *text_span = crate::error::Span::default();
        *body_label = None;
        *expected_slots = 0;
        *ctor_samples = 0;
        break_stack.clear();
        break_depths.clear();
        *capture_events = 0;
        const_regs.clear();
        *const_scan_done = false;
        *class_init = false;
        *super_call = false;
        *checks_uninitialized_this = false;
        *this_initialized = false;
        *prove_this_initialized = false;
        *steps_before_jump = false;
        *tail_append_reg = None;
        *string_inited_regs = [0; 4];
    }
}

#[derive(Default)]
pub(crate) struct CompilerScratch {
    pub(crate) funcs: Vec<FuncCtx>,
    pub(crate) buffers: BufferPool,
    pub(crate) spare_funcs: Vec<FuncCtx>,
    pub(crate) scratch_jump: Vec<bool>,
    pub(crate) ast_arena: Option<AstArena>,
    pub(crate) lazy_refs: Option<Box<LazyRefs>>,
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
        for mut ctx in self.funcs.drain(..) {
            self.buffers.take_back(&mut ctx);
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
    /// Compiles a script body starting from a global/root chunk.
    #[optimize(size)]
    pub(crate) fn finalize_current(&mut self) -> Result<ChunkId, JsError> {
        let mut f = self.funcs.pop().ok_or_else(|| {
            JsError::new(ErrorKind::InternalError, "missing active compiler frame")
        })?;
        self.snapshot_cache.truncate(self.funcs.len());
        crate::compiler::resolve_jumps(&mut f)?;
        let max_regs = f.max_regs.max(1);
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
        let cold = ChunkBody::pack_cold(
            chunk_atoms,
            handlers.into_boxed_slice(),
            child_chunks,
            const_arrays.into_boxed_slice(),
            finished.span_index,
            body_start,
        );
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
        };
        if f.steps_before_jump {
            crate::compiler::verify::fuse_superinstructions(&mut body, &mut self.scratch_jump);
        }
        verify_chunk_inner(&body)?;
        debug_assert_eq!(entry::scan_code(&body.code), Some(f.scan_bits));
        body.flags.0 |= entry::flags_from_scan(f.scan_bits);
        let parent = f.parent;
        let text_span = f.text_span;
        if self.spare_funcs.len() < 2 && f.is_worth_keeping() {
            f.clear_for_reuse();
            if self.spare_funcs.capacity() == 0 {
                self.spare_funcs.reserve_exact(2);
            }
            self.spare_funcs.push(f);
        }
        self.cur = parent.unwrap_or(0);
        Ok(self.chunks.push_with_text(body, text_span))
    }
}
