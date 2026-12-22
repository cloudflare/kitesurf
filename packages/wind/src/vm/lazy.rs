// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Deferred script compilation controls and first-call compilation helpers.

use crate::compiler::lazy_store::{LazyMemStats, LazyPolicy};
use crate::error::{ErrorKind, JsError};
use crate::value::{ChunkId, Value};

use super::dispatch_cold::Pin;
use super::{OpResult, Vm, exception};

const ERR_MAX_STACK: &str = "RuntimeLimitError: Maximum call stack size exceeded";

impl Vm {
    /// Enables deferred function compilation for scripts compiled by this VM.
    pub fn enable_lazy_compilation(&mut self, min_bytes: u32) {
        let policy = LazyPolicy {
            min_bytes,
            force: false,
        };
        self.lazy_policy = policy;
        self.lazy_enabled = true;
        self.lazy_store.policy = policy;
    }

    /// Defers every eligible function, ignoring size and immediate calls.
    pub fn enable_lazy_compilation_forced(&mut self) {
        let policy = LazyPolicy {
            min_bytes: 0,
            force: true,
        };
        self.lazy_policy = policy;
        self.lazy_enabled = true;
        self.lazy_store.policy = policy;
    }

    /// Returns true when script compilation defers functions.
    pub fn lazy_compilation_enabled(&self) -> bool {
        self.lazy_enabled
    }

    /// Compiles a classic script without executing it, optionally tagging its URL.
    pub fn compile_script_deferred(
        &mut self,
        source: &str,
        url: Option<&str>,
    ) -> Result<ChunkId, JsError> {
        let first = self.chunks.len();
        let chunk = crate::compiler::lazy_store::compile_script_source(self, source)?;
        if let Some(url) = url {
            self.chunks.set_source_url(first, url);
        }
        Ok(chunk)
    }

    /// Returns `(lazy entries created, compiled at first call, compiled source bytes)`.
    pub fn lazy_run_stats(&self) -> (u64, u64, u64) {
        (
            self.lazy_store.created,
            self.lazy_compiled,
            self.lazy_compiled_bytes,
        )
    }

    /// Returns retained lazy-entry and snapshot memory for measurement.
    pub fn lazy_mem_stats(&self) -> LazyMemStats {
        self.lazy_store.mem_stats()
    }

    /// Records `source` for the functions compiled from `first` on, when any has a text span.
    pub fn attach_source(&mut self, first: usize, source: &str) {
        let has_text = (first..self.chunks.len()).any(|index| {
            let Some(raw) = core::num::NonZeroU32::new(index as u32 + 1) else {
                return false;
            };
            self.chunks
                .get(ChunkId::new(raw))
                .and_then(|chunk| chunk.as_resident())
                .is_some_and(|body| body.text_span.end > body.text_span.start)
        });
        if !has_text {
            return;
        }
        self.chunks
            .set_source_text(first, &std::sync::Arc::from(source));
    }
}

/// Compiles one classic script, choosing the lazy, single-pass, or full path.
pub(crate) fn compile_script_chunk(vm: &mut Vm, source: &str) -> Result<ChunkId, JsError> {
    if vm.lazy_enabled && !vm.installing_builtins {
        return crate::compiler::lazy_store::compile_script_source(vm, source);
    }
    let first = vm.chunks.len();
    let chunk = if let Some(result) = crate::compiler::single_pass::try_compile_script_single_pass(
        source,
        &mut vm.heap,
        &mut vm.atoms,
        &mut vm.chunks,
    ) {
        result?
    } else {
        let program =
            crate::parser::parse_script_with_proposals(source, &mut vm.atoms, false, vm.proposals)?;
        crate::compiler::compile_script(
            &program,
            &mut vm.heap,
            &mut vm.atoms,
            &mut vm.chunks,
            false,
        )?
    };
    if !vm.installing_builtins {
        vm.attach_source(first, source);
    }
    Ok(chunk)
}

/// Executes the `CompileLazy` instruction for `lazy_id`.
#[cold]
#[inline(never)]
pub(super) fn exec_lazy_compile(
    vm: &mut Vm,
    lazy_id: u32,
    chunk_id: ChunkId,
) -> Result<(), JsError> {
    if crate::stored::is_stub(vm, chunk_id) {
        return crate::stored::load_function(vm, chunk_id);
    }
    crate::compiler::lazy_store::compile_lazy_at(vm, lazy_id, chunk_id)
}

impl Pin {
    #[cold]
    #[inline(never)]
    pub(super) fn reload_after_exception(
        &mut self,
        vm: &mut Vm,
        chunk: &mut ChunkId,
        pc: &mut u32,
        base: &mut usize,
    ) -> bool {
        let Some(frame) = vm.frames.last().copied() else {
            return false;
        };
        *pc = frame.pc;
        *chunk = frame.chunk;
        *base = frame.reg_base as usize;
        if !self.reload_chunk(vm, frame.chunk) {
            exception::fetch_error(vm, frame.chunk, frame.pc);
            return false;
        }
        self.reload_regs(vm);
        self.reload_cells(vm);
        self.reload_closure(vm, frame.closure);
        true
    }
}

/// Compiles the deferred function for `CompileLazy` and reloads the dispatch state.
pub(super) fn lazy_op(
    pin: &mut Pin,
    vm: &mut Vm,
    ipc: u32,
    chunk_id: &mut ChunkId,
    pc: &mut u32,
    reg_base: &mut usize,
) -> bool {
    // SAFETY: verify_chunk bounds the payload word of CompileLazy.
    let lazy_id = unsafe { *pin.code.add(ipc as usize + 1) };
    match exec_lazy_compile(vm, lazy_id, *chunk_id) {
        Ok(()) => {
            if !pin.reload_chunk(vm, *chunk_id) {
                exception::fetch_error(vm, *chunk_id, 0);
                return false;
            }
            pin.reload_regs(vm);
            pin.reload_cells(vm);
            if let Some(frame) = vm.frames.last().copied() {
                pin.reload_closure(vm, frame.closure);
            }
            *pc = 0;
            true
        }
        Err(error) => match exception::raise_error(vm, ipc, error) {
            OpResult::Caught => pin.reload_after_exception(vm, chunk_id, pc, reg_base),
            _ => false,
        },
    }
}

/// Validates the active frame's register window growth to `max_regs`.
pub(crate) fn lazy_frame_window(
    vm: &Vm,
    max_regs: usize,
) -> Result<Option<(usize, usize, usize)>, JsError> {
    let max_regs = max_regs.max(1);
    let Some(frame) = vm.frames.last().copied() else {
        return Ok(None);
    };
    let base = frame.reg_base as usize;
    let end = base.checked_add(max_regs).ok_or_else(stack_error)?;
    if end > u32::MAX as usize {
        return Err(stack_error());
    }
    let first_free = base
        .saturating_add(1)
        .saturating_add(usize::from(frame.argc))
        .min(end);
    Ok(Some((base, end, first_free)))
}

/// Applies a validated register window, clearing parameter holes and temporaries.
pub(crate) fn apply_lazy_frame_window(vm: &mut Vm, window: Option<(usize, usize, usize)>) {
    let Some((_base, end, first_free)) = window else {
        return;
    };
    if end > vm.regs.len() {
        vm.regs.resize(end, Value::UNDEFINED);
    }
    if first_free < end {
        vm.regs[first_free..end].fill(Value::UNDEFINED);
    }
}

fn stack_error() -> JsError {
    JsError::new(ErrorKind::RangeError, ERR_MAX_STACK)
}

#[cfg(test)]
#[path = "lazy_tests.rs"]
mod tests;
