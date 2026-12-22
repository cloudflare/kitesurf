// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Deferred script compilation controls and first-call compilation helpers.

use crate::compiler::lazy_store::{LazyMemStats, LazyPolicy, compile_lazy_at};
use crate::error::JsError;
use crate::value::ChunkId;

use super::dispatch_cold::Pin;
use super::{OpResult, Vm, exception};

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

/// Runs `CompileLazy`: compiles the function in place of its stub and starts it over. `false`
/// ends the loop, with the error of a compilation that failed and that nothing catches.
#[cold]
#[inline(never)]
pub(super) fn lazy_op(
    pin: &mut Pin,
    vm: &mut Vm,
    ipc: u32,
    chunk_id: &mut ChunkId,
    pc: &mut u32,
    reg_base: &mut usize,
) -> bool {
    let lazy_id = pin.second_word(ipc);
    match compile_lazy_at(vm, lazy_id, *chunk_id) {
        Ok(()) => super::call::restart_frame(vm),
        Err(error) => match exception::raise_error(vm, ipc, error) {
            OpResult::Caught => {}
            _ => return false,
        },
    }
    pin.reload_top(vm, chunk_id, pc, reg_base)
}

#[cfg(test)]
#[path = "lazy_tests.rs"]
mod tests;
