// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Restoring evicted chunks through the embedder's store and evicting them back.

use std::sync::Arc;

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
            ChunkStorage::Resident(_) | ChunkStorage::Freed(_) => return Ok(false),
        }
        let Some(store) = self.code_store.clone() else {
            return Ok(false);
        };
        self.restore_swapped_chunk(id, store.as_ref())?;
        Ok(true)
    }

    /// Pulls a swapped chunk back from the store and renames its globals.
    /// Stays out of line so the resident fast path keeps no decoding frame.
    #[inline(never)]
    #[optimize(size)]
    fn restore_swapped_chunk(&mut self, id: ChunkId, store: &dyn CodeStore) -> Result<(), JsError> {
        restore_chunk(&mut self.chunks, id, store)?;
        self.name_restored_globals(id);
        Ok(())
    }

    /// Makes sure that `id` is resident, restoring it from the store if needed.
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
    pub(crate) fn chunk_body(&mut self, id: ChunkId) -> Result<&ChunkBody, JsError> {
        self.ensure_resident(id)?;
        self.chunks
            .get(id)
            .and_then(Chunk::as_resident)
            .ok_or_else(|| JsError::new(ErrorKind::InternalError, "chunk is not resident"))
    }

    /// Evicts a chunk into `store`, turning its resolved globals back into names first.
    pub fn evict_chunk(&mut self, id: ChunkId, store: &dyn CodeStore) -> Result<bool, JsError> {
        let globals = &self.globals;
        if let Some(body) = self.chunks.get_mut(id).and_then(Chunk::as_resident_mut) {
            super::global_cache::name_globals(body, globals);
        }
        crate::compiler::evict_chunk(&mut self.chunks, &self.frames, id, store)
    }

    /// One pressure round's attempt to evict `id`, sparing chunks just restored.
    pub fn evict_chunk_round(
        &mut self,
        id: ChunkId,
        store: &dyn CodeStore,
    ) -> Result<bool, JsError> {
        if let Some(chunk) = self.chunks.get_mut(id)
            && chunk.spare_rounds > 0
        {
            chunk.spare_rounds -= 1;
            return Ok(false);
        }
        self.evict_chunk(id, store)
    }
}
