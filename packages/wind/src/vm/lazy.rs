// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Deferred script compilation controls and first-call compilation helpers.

use alloc::sync::Arc;

use crate::compiler::bytecode::{ChunkMark, CodeStats, SourceText, source_text_from_str};
use crate::compiler::lazy_store::{LazyMemStats, LazyPolicy};
use crate::error::JsError;
use crate::value::ChunkId;

use super::{OpResult, Vm, exception};

impl Vm {
    /// Minimum function byte length deferred by page realms and standalone benchmarks.
    /// Shared so the bench crate and the nesting test run the same parser path as pages.
    pub const DEFAULT_LAZY_MIN_BYTES: u32 = 256;

    /// Enables deferred function compilation for scripts compiled by this VM.
    pub fn enable_lazy_compilation(&mut self, min_bytes: u32) {
        let min_bytes = if cfg!(feature = "preparse_all") {
            1
        } else {
            min_bytes
        };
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
        self.check_runnable()?;
        let mut guard = self.begin_critical_section();
        let vm = guard.vm();
        let first = vm.chunks.mark();
        let compiled = crate::compiler::lazy_store::compile_script_source(vm, source);
        if compiled.is_ok()
            && let Some(url) = url
        {
            vm.set_source_url(first, url);
        }
        guard.disarm();
        compiled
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

    /// Returns bytecode, source-text, and metadata counters across chunks and lazy scripts.
    /// Delegates to `ChunkArena::code_stats` so `lazy_store` stays crate-private.
    pub fn code_stats(&self) -> CodeStats {
        self.chunks.code_stats(&self.lazy_store)
    }

    /// Returns `(distinct_texts, total_bytes)` for source texts held by chunks and lazy scripts.
    /// Delegates to `ChunkArena::source_stats` so `lazy_store` stays crate-private.
    pub fn source_stats(&self) -> (usize, usize) {
        self.chunks.source_stats(&self.lazy_store)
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
                .map_or(crate::atom::Atom::INVALID, |entry| entry.name()),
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
                .map_or(0, |entry| self.lazy_store.length_of(*lazy_id, entry)),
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
                .map(|entry| crate::compiler::bytecode::ChunkFlags(entry.chunk_flags())),
            _ => chunk.flags(),
        }
    }

    // Returns a chunk's parameter length when its flags are still present, in one lookup.
    // Combines `chunk_flags().is_some()` and `chunk_length()` for `bind_plain_closure`.
    #[inline(always)]
    pub(crate) fn chunk_plain_length(&self, id: ChunkId) -> Option<u16> {
        let chunk = self.chunks.get(id)?;
        match &chunk.storage {
            crate::compiler::bytecode::ChunkStorage::Resident(_)
            | crate::compiler::bytecode::ChunkStorage::Swapped(_) => Some(chunk.length()),
            crate::compiler::bytecode::ChunkStorage::Lazy(lazy_id) => {
                let entry = self.lazy_store.entry(*lazy_id)?;
                Some(self.lazy_store.length_of(*lazy_id, entry))
            }
            crate::compiler::bytecode::ChunkStorage::Freed(_) => None,
        }
    }

    /// Assigns `url` to every chunk that was added after `mark`.
    pub fn set_source_url(&mut self, mark: ChunkMark, url: impl Into<Arc<str>>) {
        self.set_source_url_arc(mark, url.into());
    }

    #[optimize(size)]
    pub fn set_source_url_arc(&mut self, mark: ChunkMark, url: Arc<str>) {
        let sid = self.chunks.set_source_url_arc(mark, Arc::clone(&url));
        self.lazy_store
            .set_url_for_chunks(&self.chunks, mark, url, sid);
    }

    pub fn chunk_source_text(&self, id: ChunkId) -> Option<&str> {
        self.chunks.source_text(&self.lazy_store, id)
    }

    #[optimize(size)]
    pub fn chunk_script_source(&self, id: ChunkId) -> Option<SourceText> {
        let chunk = self.chunks.get(id)?;
        match &chunk.storage {
            crate::compiler::bytecode::ChunkStorage::Lazy(lazy_id) => {
                let entry = self.lazy_store.entry(*lazy_id)?;
                let script = self.lazy_store.script_of(*lazy_id, entry);
                self.lazy_store.script_source(script)
            }
            _ => self
                .chunks
                .source_text_by_id(self.chunks.source_id_of(id))
                .cloned(),
        }
    }

    #[optimize(size)]
    pub(crate) fn chunk_source_url(&self, id: ChunkId) -> Option<&str> {
        let chunk = self.chunks.get(id)?;
        match &chunk.storage {
            crate::compiler::bytecode::ChunkStorage::Lazy(lazy_id) => {
                let entry = self.lazy_store.entry(*lazy_id)?;
                let script = self.lazy_store.script_of(*lazy_id, entry);
                self.lazy_store.script_url_ref(script).map(Arc::as_ref)
            }
            _ => self
                .chunks
                .source_url_by_id(self.chunks.source_id_of(id))
                .map(Arc::as_ref),
        }
    }

    #[optimize(size)]
    pub(crate) fn chunk_source_url_arc(&self, id: ChunkId) -> Option<Arc<str>> {
        let chunk = self.chunks.get(id)?;
        match &chunk.storage {
            crate::compiler::bytecode::ChunkStorage::Lazy(lazy_id) => {
                let entry = self.lazy_store.entry(*lazy_id)?;
                let script = self.lazy_store.script_of(*lazy_id, entry);
                self.lazy_store.script_url_ref(script).cloned()
            }
            _ => self
                .chunks
                .source_url_by_id(self.chunks.source_id_of(id))
                .cloned(),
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
    compile_script_eager(vm, source, None, || source_text_from_str(source))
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
    compile_script_eager(vm, source, Some(Arc::clone(source)), || Arc::clone(source))
}

fn compile_script_eager(
    vm: &mut Vm,
    source: &str,
    source_text: Option<SourceText>,
    into_text: impl FnOnce() -> SourceText,
) -> Result<ChunkId, JsError> {
    let first = vm.chunks.mark();
    vm.heap.ensure_parse_room(source.len());
    let program = crate::parser::parse_script_rules(
        source,
        &mut vm.atoms,
        false,
        crate::parser::EvalRules {
            proposals: vm.proposals,
            skip_lazy_blocks: true,
            skip_lazy_refs: true,
            source_text,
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

/// Runs `CompileLazy`: compiles the function in place of its stub and starts it over. `false`
/// ends the loop, with the error of a compilation that failed and that nothing catches.
#[cold]
#[inline(never)]
pub(super) fn lazy_op(vm: &mut Vm, _lazy_id: u32, instr_pc: u32) -> bool {
    let Some(chunk) = vm.top_frame().map(|frame| frame.chunk()) else {
        return false;
    };
    match vm.load_chunk(chunk) {
        Ok(true) => {
            super::call::restart_frame(vm);
            true
        }
        Ok(false) => {
            let err = crate::error::JsError::new(
                crate::error::ErrorKind::InternalError,
                "invalid lazy stub",
            );
            matches!(exception::raise_error(vm, instr_pc, err), OpResult::Caught)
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
