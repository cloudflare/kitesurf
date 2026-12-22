// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Kind-specific payload structs owned by the heap's typed arenas.

use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use crate::atom::Atom;
use crate::value::{ChunkId, ObjectId, ShapeId, StringId, UpvalId, Value};

/// Dynamic symbol payload.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SymbolData {
    /// The host remembers this symbol by its id, so the id must not go to another symbol.
    pub(crate) pinned: bool,
    /// Optional description string.
    pub description: Option<StringId>,
    /// `true` for `Symbol.for` registry symbols.
    pub registered: bool,
}

/// Closure data stored in the closure arena.
#[derive(Clone, Debug, Default)]
pub struct ClosureData {
    /// Active bytecode chunk for the closure.
    pub chunk: Option<ChunkId>,
    /// Captured environment object.
    pub env: Option<ObjectId>,
    /// Captured upvalue cells.
    pub upvalues: Vec<UpvalId>,
    /// `[[HomeObject]]` of a method; arrow and eval closures copy their creator's, as
    /// `super` resolves through the nearest non-arrow function.
    pub home: Option<ObjectId>,
}

/// Closed upvalue cell.
#[derive(Clone, Copy, Debug, Default)]
pub struct UpvalueCell {
    /// Captured value.
    pub value: Value,
    /// The cell still aliases a live register. The VM hands it to the next closure that
    /// captures the register, so it has to outlive the closures that hold it now.
    pub open: bool,
}

/// ArrayBuffer backing storage.
#[derive(Clone, Debug, Default)]
pub struct ArrayBufferData {
    /// Byte storage.
    pub bytes: Vec<u8>,
    /// `true` after detach or transfer.
    pub detached: bool,
}

/// TypedArray view metadata.
#[derive(Clone, Copy, Debug, Default)]
pub struct TypedArrayData {
    /// Referenced `ArrayBuffer` object.
    pub buffer: Option<ObjectId>,
    /// Byte offset into the buffer.
    pub byte_offset: u32,
    /// Element count.
    pub length: u32,
    /// Element kind code.
    pub kind: u8,
}

/// `WeakMap` ephemeron entries.
#[derive(Clone, Debug, Default)]
pub struct WeakMapData {
    /// Keys compare by identity. The collector removes an entry before it frees its key, so an
    /// id that is used again never matches an old entry and lookups need not check liveness.
    pub entries: FxHashMap<Value, Value>,
}

/// `WeakSet` entries.
#[derive(Clone, Debug, Default)]
pub struct WeakSetData {
    /// Values compare by identity and leave before their ids can be used again,
    /// like the keys of `WeakMapData`.
    pub entries: FxHashSet<Value>,
}

/// `WeakRef` target.
#[derive(Clone, Copy, Debug, Default)]
pub struct WeakRefData {
    /// Weakly held target, or `None` after clearing.
    pub target: Option<Value>,
}

/// One `FinalizationRegistry` registration.
#[derive(Clone, Copy, Debug)]
pub struct FinalizationRegistration {
    /// Weakly held target.
    pub target: Value,
    /// Strongly held cleanup value.
    pub held: Value,
    /// Weakly held unregister token.
    pub unregister_token: Value,
}

/// `FinalizationRegistry` registrations.
#[derive(Clone, Debug, Default)]
pub struct FinalizationRegistryData {
    /// Strongly held cleanup callback, kept out of the object's properties
    /// so page script can neither read nor replace it.
    pub cleanup: Value,
    /// Registered cleanup cells.
    pub registrations: Vec<FinalizationRegistration>,
    pub(crate) ready: std::collections::VecDeque<FinalizationRegistration>,
    /// Set while the registry waits in `Heap::pending_finalizations`,
    /// so each registry has at most one queued cleanup job.
    pub queued: bool,
}

/// `Proxy` target and handler.
#[derive(Clone, Copy, Debug, Default)]
pub struct ProxyData {
    /// Proxy target value.
    pub target: Value,
    /// Proxy handler value.
    pub handler: Value,
    /// `true` after revocation.
    pub revoked: bool,
}

/// Names a slot of the compiled-pattern cache. Stamps are unique in the process, because a cloned
/// heap can reach a thread whose cache holds other patterns in the same slots.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CompiledHandle {
    pub slot: u32,
    pub stamp: u32,
}

/// `RegExp` source and flag strings.
#[derive(Clone, Copy, Debug, Default)]
pub struct RegExpData {
    /// Source pattern string.
    pub source: StringId,
    /// Canonical flag string.
    pub flags: StringId,
    /// Parsed flag bits. Without `PARSED` they are unknown, because the bootstrap constructor
    /// stores its flags unchecked.
    pub flags_bits: u32,
    pub compiled: CompiledHandle,
}

impl RegExpData {
    pub const PARSED: u32 = 1 << 16;

    pub fn new(source: StringId, flags: StringId, bits: u16) -> Self {
        Self {
            source,
            flags,
            flags_bits: u32::from(bits) | Self::PARSED,
            compiled: CompiledHandle::default(),
        }
    }
}

/// RegExp lookups that every match would otherwise repeat. A host can run several realms on one
/// heap, so each answer that depends on the realm names the prototype it is for.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RegExpLookups {
    pub(crate) last_index: Option<Atom>,
    pub(crate) match_shape: Option<ShapeId>,
    pub(crate) protocol: Option<(u64, ObjectId, bool)>,
    pub(crate) legacy: Option<(ObjectId, ObjectId)>,
}

/// Promise settlement state.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PromiseState {
    /// Not yet settled.
    #[default]
    Pending,
    /// Fulfilled with a value.
    Fulfilled,
    /// Rejected with a reason.
    Rejected,
}

/// Promise state, result, and reaction capabilities.
#[derive(Clone, Debug, Default)]
pub struct PromiseData {
    /// Settlement state.
    pub state: PromiseState,
    /// Settlement value or reason.
    pub result: Value,
    /// Reactive promise objects waiting on this promise.
    pub reactions: Vec<ObjectId>,
}

/// Generator execution state.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum GeneratorState {
    /// Created but not started.
    #[default]
    SuspendedStart,
    /// Suspended at a `yield`.
    SuspendedYield,
    /// Currently executing.
    Executing,
    /// Finished normally or by exception.
    Completed,
}

/// Generator saved state.
#[derive(Clone, Debug, Default)]
pub struct GeneratorData {
    /// Current generator state.
    pub state: GeneratorState,
    /// Saved register values.
    pub saved: Vec<Value>,
    /// Upvalues captured by the frame, paired with their register offsets.
    pub saved_upvalues: Vec<(u16, UpvalId)>,
}

/// Mapping cells of a mapped `arguments` object, indexed by element index.
#[derive(Clone, Debug, Default)]
pub struct ArgumentsData {
    /// `Some` only for indices linked to a parameter binding.
    pub map: Vec<Option<UpvalId>>,
}

/// Stack of an error object: compact until something reads it, since most are never read.
#[derive(Clone, Debug)]
pub enum StackTraceData {
    /// Chunks of the frames that were running at construction, innermost first.
    Frames(SmallVec<[ChunkId; 8]>),
    /// Text rendered by the first read.
    Text(StringId),
    /// Value assigned through the stack setter.
    Override(Value),
}

impl super::arena::BufferBytes for SymbolData {}

impl super::arena::BufferBytes for ClosureData {
    fn buffer_bytes(&self) -> usize {
        self.upvalues.capacity() * core::mem::size_of::<UpvalId>()
    }
}

impl super::arena::BufferBytes for UpvalueCell {}

impl super::arena::BufferBytes for ArrayBufferData {
    fn buffer_bytes(&self) -> usize {
        self.bytes.capacity()
    }
}

impl super::arena::BufferBytes for TypedArrayData {}

impl super::arena::BufferBytes for num_bigint::BigInt {
    fn buffer_bytes(&self) -> usize {
        (self.bits() as usize / 32 + 1) * 4
    }
}

impl<T> super::arena::BufferBytes for Vec<T> {
    fn buffer_bytes(&self) -> usize {
        self.capacity() * core::mem::size_of::<T>()
    }
}

impl super::arena::BufferBytes for WeakMapData {
    fn buffer_bytes(&self) -> usize {
        self.entries.capacity() * (core::mem::size_of::<(Value, Value)>() + 1)
    }
}

impl super::arena::BufferBytes for WeakSetData {
    fn buffer_bytes(&self) -> usize {
        self.entries.capacity() * (core::mem::size_of::<Value>() + 1)
    }
}

impl super::arena::BufferBytes for WeakRefData {}

impl super::arena::BufferBytes for FinalizationRegistration {}

impl super::arena::BufferBytes for FinalizationRegistryData {
    fn buffer_bytes(&self) -> usize {
        self.registrations.capacity() * core::mem::size_of::<FinalizationRegistration>()
            + self.ready.capacity() * core::mem::size_of::<FinalizationRegistration>()
    }
}

impl super::arena::BufferBytes for ProxyData {}

impl super::arena::BufferBytes for RegExpData {}

impl super::arena::BufferBytes for PromiseData {
    fn buffer_bytes(&self) -> usize {
        self.reactions.capacity() * core::mem::size_of::<ObjectId>()
    }
}

impl super::arena::BufferBytes for GeneratorData {
    fn buffer_bytes(&self) -> usize {
        self.saved.capacity() * core::mem::size_of::<Value>()
            + self.saved_upvalues.capacity() * core::mem::size_of::<(u16, UpvalId)>()
    }
}

impl super::arena::BufferBytes for ArgumentsData {
    fn buffer_bytes(&self) -> usize {
        self.map.capacity() * core::mem::size_of::<Option<UpvalId>>()
    }
}

impl super::arena::BufferBytes for StackTraceData {
    fn buffer_bytes(&self) -> usize {
        match self {
            Self::Frames(frames) => {
                if frames.spilled() {
                    frames.capacity() * core::mem::size_of::<ChunkId>()
                } else {
                    0
                }
            }
            Self::Text(_) | Self::Override(_) => 0,
        }
    }
}
