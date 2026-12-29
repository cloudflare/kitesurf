// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Frozen fixed-width 32-bit register bytecode ISA, chunks, and inline caches.

mod source_text;


use crate::atom::Atom;
use crate::error::Span;

/// Highest parameter count that still leaves room for the slot offset in `u16`.
pub(crate) const MAX_PARAM_COUNT: usize = u16::MAX as usize - 1;
/// Metadata for a bytecode chunk evicted to `CodeStore`.
#[derive(Clone, Debug)]
pub struct SwappedChunk {
    pub key: u64,
    pub byte_len: u32,
    pub(crate) digest: [u8; 16],
    // What a closure reads before its name and length become own properties.
    pub(crate) name: Atom,
    pub(crate) inferred_name: Atom,
    pub(crate) length: u16,
    pub(crate) flags: u16,
}

/// Resident or swapped storage state (illegal mixed states unrepresentable).
#[derive(Clone, Debug)]
pub enum ChunkStorage {
}

#[derive(Clone, Debug)]
pub struct Chunk {
}

impl Chunk {
        Self {
        }
    }

    /// Returns a shared reference if the chunk is resident.
    #[inline]
    pub fn as_resident(&self) -> Option<&ChunkBody> {
        match &self.storage {
        }
    }

    #[inline]
        match &mut self.storage {
        }
    }
            ChunkStorage::Swapped(meta) => meta.name,

    /// What the property `name` of a function with this code starts with, also while evicted.
    pub(crate) fn property_name(&self) -> Atom {
        match &self.storage {
            ChunkStorage::Resident(body) => body.property_name(),
            ChunkStorage::Swapped(meta) => {
                if meta.name.is_invalid() {
                    meta.inferred_name
                } else {
                    meta.name
                }
            }
            ChunkStorage::Freed(name) => *name,
        }
    }

    /// Returns the parameter length of the code, also while the chunk is evicted.
    pub(crate) fn length(&self) -> u16 {
        match &self.storage {
            ChunkStorage::Resident(body) => body.length,
            ChunkStorage::Swapped(meta) => meta.length,
        }
    }

    /// Returns the flags of the code, or `None` when nothing of it is left.
    pub(crate) fn flags(&self) -> Option<ChunkFlags> {
        match &self.storage {
            ChunkStorage::Resident(body) => Some(body.flags),
            ChunkStorage::Swapped(meta) => Some(ChunkFlags(meta.flags)),
        }
    }

        }
    }

    }

    /// Memory that this chunk's code owns, for callers outside this crate.
    pub fn memory_bytes(&self) -> usize {
        self.bytes()
    }

        }
    }
}
