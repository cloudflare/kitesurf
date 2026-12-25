// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Deferred script compilation controls and first-call compilation helpers.

use std::sync::Arc;

use crate::compiler::bytecode::{ChunkMark, SourceText, source_text_from_str};
use crate::compiler::lazy_store::{LazyMemStats, LazyPolicy, compile_lazy_at};
use crate::error::JsError;
use crate::value::ChunkId;

use super::{OpResult, Vm, exception};

impl Vm {
    /// Minimum function byte length deferred by page realms and standalone benchmarks.
    /// Shared so wind-bench and the nesting test run the same parser path as pages.
    pub const DEFAULT_LAZY_MIN_BYTES: u32 = 256;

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

    pub fn begin_atom_pin(&mut self) {
        self.atom_pin_depth += 1;
        self.extend_atom_pin();
    }
    pub fn extend_atom_pin(&mut self) {
        if self.atom_pin_depth > 0 {
            self.atom_pin_end = self.atom_pin_end.max(self.atoms.len());
        }
    }
    pub fn end_atom_pin(&mut self) {
        self.atom_pin_depth = self.atom_pin_depth.saturating_sub(1);
        if self.atom_pin_depth == 0 {
            self.atom_pin_end = 0;
        }
    }

    /// Compiles a classic script without executing it, optionally tagging its URL.
    pub fn compile_script_deferred(
        &mut self,
        source: &str,
        url: Option<&str>,
    ) -> Result<ChunkId, JsError> {
        let first = self.chunks.mark();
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

    #[inline]
    pub(crate) fn chunk_name(&self, id: ChunkId) -> crate::atom::Atom {
        let Some(chunk) = self.chunks.get(id) else {
            return crate::atom::Atom::INVALID;
        };
        match &chunk.storage {
            crate::compiler::bytecode::ChunkStorage::Lazy(lazy_id) => self
                .lazy_store
                .entry(*lazy_id)
                .map_or(crate::atom::Atom::INVALID, |entry| entry.name),
            _ => chunk.name(),
        }
    }

    #[inline]
    pub(crate) fn chunk_property_name(&self, id: ChunkId) -> crate::atom::Atom {
        let Some(chunk) = self.chunks.get(id) else {
            return crate::atom::Atom::INVALID;
        };
        match &chunk.storage {
            crate::compiler::bytecode::ChunkStorage::Lazy(lazy_id) => self
                .lazy_store
                .entry(*lazy_id)
                .map_or(crate::atom::Atom::INVALID, |entry| entry.property_name()),
            _ => chunk.property_name(),
        }
    }

    #[inline]
    pub(crate) fn chunk_length(&self, id: ChunkId) -> u16 {
        let Some(chunk) = self.chunks.get(id) else {
            return 0;
        };
        match &chunk.storage {
            crate::compiler::bytecode::ChunkStorage::Lazy(lazy_id) => self
                .lazy_store
                .entry(*lazy_id)
                .map_or(0, |entry| entry.length),
            _ => chunk.length(),
        }
    }

    #[inline]
    pub(crate) fn chunk_flags(&self, id: ChunkId) -> Option<crate::compiler::bytecode::ChunkFlags> {
        let chunk = self.chunks.get(id)?;
        match &chunk.storage {
            crate::compiler::bytecode::ChunkStorage::Lazy(lazy_id) => self
                .lazy_store
                .entry(*lazy_id)
                .map(|entry| crate::compiler::bytecode::ChunkFlags(entry.chunk_flags)),
            _ => chunk.flags(),
        }
    }

    /// Records `source` for the code compiled after `mark`.
    pub fn attach_source(&mut self, mark: ChunkMark, source: &str) {
        self.attach_source_shared(mark, &source_text_from_str(source));
    }

    /// Records shared `SourceText` for the code compiled after `mark` without copying it.
    /// Keeps eager and owned script paths on the caller's single source allocation.
    pub(crate) fn attach_source_shared(&mut self, mark: ChunkMark, source: &SourceText) {
        self.chunks.add_source(mark, source);
        let bytes = self.chunks.page_bytes();
        self.heap.external.set_code_bytes(bytes);
    }
}

/// Compiles one classic script, choosing the lazy or full AST path.
pub(crate) fn compile_script_chunk(vm: &mut Vm, source: &str) -> Result<ChunkId, JsError> {
    if vm.lazy_enabled && !vm.installing_builtins {
        return crate::compiler::lazy_store::compile_script_source(vm, source);
    }
    compile_script_eager(vm, source, || source_text_from_str(source))
}

/// Compiles one classic script from shared `SourceText` without copying its bytes.
/// Both lazy and eager paths attach clones of `source` directly after parsing.
pub(crate) fn compile_script_chunk_shared(
    vm: &mut Vm,
    source: &SourceText,
) -> Result<ChunkId, JsError> {
    if vm.lazy_enabled && !vm.installing_builtins {
        return crate::compiler::lazy_store::compile_script_source_shared(vm, source);
    }
    compile_script_eager(vm, source, || Arc::clone(source))
}

fn compile_script_eager(
    vm: &mut Vm,
    source: &str,
    into_text: impl FnOnce() -> SourceText,
) -> Result<ChunkId, JsError> {
    let first = vm.chunks.mark();
    let program = crate::parser::parse_script_rules(
        source,
        &mut vm.atoms,
        false,
        crate::parser::EvalRules {
            proposals: vm.proposals,
            skip_lazy_blocks: true,
            ..Default::default()
        },
    )?;
    let chunk = crate::compiler::compile_script(
        &program,
        &mut vm.heap,
        &mut vm.atoms,
        &mut vm.chunks,
        false,
    )?;
    drop(program);
    if !vm.installing_builtins {
        vm.attach_source_shared(first, &into_text());
    }
    Ok(chunk)
}

/// Compiles a deferred chunk in place and rewrites module binding names in it.
pub(crate) fn compile_lazy_chunk(vm: &mut Vm, lazy_id: u32, chunk: ChunkId) -> Result<(), JsError> {
    compile_lazy_at(vm, lazy_id, chunk)?;
    crate::module::rewrite::rewrite_lazy_module_chunk(vm, chunk)
}

/// Runs `CompileLazy`: compiles the function in place of its stub and starts it over. `false`
/// ends the loop, with the error of a compilation that failed and that nothing catches.
#[cold]
#[inline(never)]
pub(super) fn lazy_op(vm: &mut Vm, lazy_id: u32, instr_pc: u32) -> bool {
    let Some(chunk) = vm.top_frame().map(|frame| frame.chunk()) else {
        return false;
    };
    vm.heap.strings.clear_large_view();
    match compile_lazy_chunk(vm, lazy_id, chunk) {
        Ok(()) => {
            super::call::restart_frame(vm);
            true
        }
        Err(error) => matches!(
            exception::raise_error(vm, instr_pc, error),
            OpResult::Caught
        ),
    }
}

#[cfg(test)]
#[path = "lazy_tests.rs"]
mod tests;
