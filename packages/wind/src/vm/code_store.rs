// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Restoring evicted chunks through the embedder's store and evicting them back.

use alloc::sync::Arc;

use crate::compiler::bytecode::{Chunk, ChunkBody, ChunkStorage};
use crate::compiler::restore_chunk;
use crate::error::{ErrorKind, JsError};
use crate::host::CodeStore;
use crate::value::ChunkId;

use super::Vm;

/// A store that a `Vm` can keep. Realm snapshots are shared between threads, so a store that
/// belongs to one thread needs a handle that finds it there.
pub type SharedCodeStore = dyn CodeStore + Send + Sync;

impl Vm {
    /// Sets the store that can give evicted chunks back. Without one nothing is restored.
    pub fn set_code_store(&mut self, store: Arc<SharedCodeStore>) {
        self.code_store = Some(store);
    }

    /// Restores one evicted chunk if a store is installed. Returns whether it loaded new code.
    pub fn load_chunk(&mut self, id: ChunkId) -> Result<bool, JsError> {
        let Some(chunk) = self.chunks.get(id) else {
            return Ok(false);
        };
        match &chunk.storage {
            ChunkStorage::Swapped(_) => {}
            ChunkStorage::Lazy(lazy_id) => {
                let lazy_id = *lazy_id;
                crate::compiler::lazy_store::compile_lazy_at(self, lazy_id, id)?;
                return Ok(true);
            }
            ChunkStorage::Resident(_) | ChunkStorage::Freed(_) => return Ok(false),
        }
        let Some(store) = self.code_store.clone() else {
            return Ok(false);
        };
        restore_chunk(&mut self.chunks, id, store.as_ref())?;
        self.name_restored_globals(id);
        Ok(true)
    }

    /// Makes sure that `id` is resident, restoring it from the store if needed.
    /// Kept cold so resident callers avoid the out-of-line reload path.
    #[cold]
    #[inline(never)]
    pub(crate) fn ensure_resident(&mut self, id: ChunkId) -> Result<(), JsError> {
        self.load_chunk(id)?;
        if self.chunks.get(id).and_then(Chunk::as_resident).is_none() {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "chunk is not resident",
            ));
        }
        Ok(())
    }

    /// Returns the resident body of `id`, restoring it from the store if needed.
    /// Resident chunks skip `ensure_resident` and `load_chunk` altogether.
    #[inline]
    pub(crate) fn chunk_body(&mut self, id: ChunkId) -> Result<&ChunkBody, JsError> {
        if self.chunks.get(id).and_then(Chunk::as_resident).is_none() {
            self.ensure_resident(id)?;
        }
        self.chunks
            .get(id)
            .and_then(Chunk::as_resident)
            .ok_or_else(|| JsError::new(ErrorKind::InternalError, "chunk is not resident"))
    }

    /// Evicts a chunk into `store`, naming its resolved globals in the stored bytes.
    /// Clears caches holding chunk pointers or eviction epochs whenever a chunk leaves memory.
    pub fn evict_chunk(&mut self, id: ChunkId, store: &dyn CodeStore) -> Result<bool, JsError> {
        if self.suspended_exec_depth > 0 {
            return Ok(false);
        }
        let evicted = crate::compiler::swap::evict_chunk_named(
            &mut self.chunks,
            &self.frames,
            id,
            store,
            Some(&self.globals),
        )?;
        if evicted {
            self.clear_evicted_code_caches();
        }
        Ok(evicted)
    }

    /// Drops cached chunk pointers and eviction-keyed tables after a chunk is swapped out.
    /// Kept cold so swap-out clearing adds no code to hot call or property lookup paths.
    #[cold]
    #[inline(never)]
    fn clear_evicted_code_caches(&mut self) {
        self.call_cache.clear();
        self.proto_cache.clear_getters();
        super::instance_of::clear_code_caches(self);
        if self.parked_gen.is_some() {
            super::iter::spill_parked(self);
        }
        self.source_tables.clear_pos_cache();
        self.heap.literal_settled = None;
    }

    /// One pressure round's attempt to evict `id`, sparing chunks just restored.
    pub fn evict_chunk_round(
        &mut self,
        id: ChunkId,
        store: &dyn CodeStore,
    ) -> Result<bool, JsError> {
        if self.chunks.consume_spare_round(id) {
            return Ok(false);
        }
        self.evict_chunk(id, store)
    }

    /// Restores an evicted chunk from `store` and renames globals when name lookup is active.
    /// Binds restoration to `Vm` so external callers cannot mutate the chunk arena directly.
    pub fn restore_chunk(&mut self, id: ChunkId, store: &dyn CodeStore) -> Result<(), JsError> {
        restore_chunk(&mut self.chunks, id, store)?;
        self.name_restored_globals(id);
        Ok(())
    }
}
