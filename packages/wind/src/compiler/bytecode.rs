// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Frozen fixed-width 32-bit register bytecode ISA, chunks, and inline caches.

mod arena;
mod body;
mod cache;
mod cold;
mod const_array;
mod constants;
pub(crate) mod decode;
pub(crate) mod entry;
pub(crate) mod fuse;
mod isa;
pub(crate) mod leaf_plan;
mod known_error;
pub(crate) mod layout;
pub(crate) mod number;
mod operands;
mod source_text;
mod spans;
mod verified;

include!("bytecode/exports.rs");
use alloc::boxed::Box;

pub(crate) use arena::trim_list;
pub use arena::{ChunkArena, ChunkMark, CodeStats};
pub(crate) use constants::{CONST_ARRAY_MIN_LEN, pack_const_array};
pub(crate) use source_text::WeakSourceText;
pub use source_text::{SourceText, source_text_from_str, source_text_from_string};
pub use verified::VerifiedChunkBody;

use crate::atom::Atom;
use crate::error::Span;
use crate::value::{ChunkId, Value};

/// Highest parameter count that still leaves room for the slot offset in `u16`.
pub(crate) const MAX_PARAM_COUNT: usize = u16::MAX as usize - 1;
/// Metadata for a bytecode chunk evicted to `CodeStore`.
#[derive(Clone, Debug)]
pub struct SwappedChunk {
    pub key: u64,
    pub byte_len: u32,
    pub(crate) digest: [u8; 16],
    // Swap bytes contain arena IDs, not copies of their referents. The collector and atom
    // reclaimer must see those IDs even when the store cannot restore the chunk yet.
    pub(crate) roots: Box<[Value]>,
    pub(crate) atoms: Box<[Atom]>,
    pub(crate) children: Box<[ChunkId]>,
    // What a closure reads before its name and length become own properties.
    pub(crate) name: Atom,
    pub(crate) inferred_name: Atom,
    pub(crate) length: u16,
    pub(crate) flags: u16,
    pub(crate) source_id: u32,
    pub(crate) source_span: Span,
}

impl SwappedChunk {
    fn bytes(&self) -> usize {
        core::mem::size_of::<Self>()
            + core::mem::size_of_val(&*self.roots)
            + core::mem::size_of_val(&*self.atoms)
            + core::mem::size_of_val(&*self.children)
    }
}

/// Resident or swapped storage state (illegal mixed states unrepresentable).
#[derive(Clone, Debug)]
pub enum ChunkStorage {
    Resident(Box<VerifiedChunkBody>),
    Swapped(Box<SwappedChunk>),
    Lazy(u32),
    /// Nothing could run the code any more. The name stays while a stack trace mentions the
    /// chunk, and without a name the place in the table is free.
    Freed(Atom),
}

/// Arena slot holding a compiled chunk. The running frames are what protects one from eviction,
/// because counting them here would add two writes to every call.
#[derive(Clone, Debug)]
pub struct Chunk {
    pub(crate) entry: Entry,
    pub(crate) storage: ChunkStorage,
}

const _: () = crate::platform::assert_size_32::<Chunk>(16);

/// Where the body of a generator starts after the code for its parameters, and the chunk with
/// only that code, which the first call creates.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Prologue {
    pub(crate) end: u32,
    pub(crate) chunk: Option<ChunkId>,
}

impl Chunk {
    /// Wraps a verified resident body so only verified bytecode can enter a `Chunk`.
    /// Construction is infallible because verification ran before wrapping.
    pub fn resident(body: VerifiedChunkBody) -> Self {
        Self::with_storage(ChunkStorage::Resident(Box::new(body)))
    }

    /// Exposes chunk storage read-only so external callers can inspect without mutating it.
    /// Direct field writes stay crate-private to preserve verified bytecode invariants.
    #[inline]
    pub fn storage(&self) -> &ChunkStorage {
        &self.storage
    }
    pub(crate) fn lazy(lazy_id: u32) -> Self {
        Self::with_storage(ChunkStorage::Lazy(lazy_id))
    }

    fn with_storage(storage: ChunkStorage) -> Self {
        Self {
            entry: Entry::default(),
            storage,
        }
    }

    /// Returns a shared reference if the chunk is resident.
    #[inline]
    pub fn as_resident(&self) -> Option<&ChunkBody> {
        match &self.storage {
            ChunkStorage::Resident(body) => Some(body.as_body()),
            ChunkStorage::Lazy(_) | ChunkStorage::Swapped(_) | ChunkStorage::Freed(_) => None,
        }
    }

    /// Returns a mutable verified handle if the chunk is resident.
    /// Keeps mutations restricted to invariant-preserving methods on `VerifiedChunkBody`.
    #[inline]
    pub(crate) fn as_verified_mut(&mut self) -> Option<&mut VerifiedChunkBody> {
        match &mut self.storage {
            ChunkStorage::Resident(body) => Some(body),
            ChunkStorage::Lazy(_) | ChunkStorage::Swapped(_) | ChunkStorage::Freed(_) => None,
        }
    }

    /// Returns the compiled function name, also while the chunk is evicted.
    pub(crate) fn name(&self) -> Atom {
        match &self.storage {
            ChunkStorage::Resident(body) => body.name,
            ChunkStorage::Swapped(meta) => meta.name,
            ChunkStorage::Lazy(_) => Atom::INVALID,
            ChunkStorage::Freed(name) => *name,
        }
    }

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
            ChunkStorage::Lazy(_) => Atom::INVALID,
            ChunkStorage::Freed(name) => *name,
        }
    }

    /// Returns the parameter length of the code, also while the chunk is evicted.
    pub(crate) fn length(&self) -> u16 {
        match &self.storage {
            ChunkStorage::Resident(body) => body.length,
            ChunkStorage::Swapped(meta) => meta.length,
            ChunkStorage::Lazy(_) | ChunkStorage::Freed(_) => 0,
        }
    }

    /// Returns the flags of the code, or `None` when nothing of it is left.
    pub(crate) fn flags(&self) -> Option<ChunkFlags> {
        match &self.storage {
            ChunkStorage::Resident(body) => Some(body.flags),
            ChunkStorage::Swapped(meta) => Some(ChunkFlags(meta.flags)),
            ChunkStorage::Lazy(_) | ChunkStorage::Freed(_) => None,
        }
    }

    /// Values that live as long as the code. An evicted chunk still has them, because the
    /// stored bytes only name them.
    pub(crate) fn constants(&self) -> &[Value] {
        match &self.storage {
            ChunkStorage::Resident(body) => &body.consts,
            ChunkStorage::Swapped(meta) => &meta.roots,
            ChunkStorage::Lazy(_) | ChunkStorage::Freed(_) => &[],
        }
    }

    pub(crate) fn child_chunks(&self) -> &[ChunkId] {
        match &self.storage {
            ChunkStorage::Resident(body) => body.child_chunks(),
            ChunkStorage::Swapped(meta) => &meta.children,
            ChunkStorage::Lazy(_) | ChunkStorage::Freed(_) => &[],
        }
    }

    /// Memory that this chunk's code owns, for callers outside this crate.
    pub fn memory_bytes(&self) -> usize {
        self.bytes()
    }

    /// Memory that goes away with the code, except for the text, which chunks share.
    /// The place in the table is not part of it.
    pub(crate) fn bytes(&self) -> usize {
        match &self.storage {
            ChunkStorage::Resident(body) => body.bytes(),
            ChunkStorage::Swapped(meta) => meta.bytes(),
            ChunkStorage::Lazy(_) | ChunkStorage::Freed(_) => 0,
        }
    }
}
