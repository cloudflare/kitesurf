// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Kind-specific payload structs owned by the heap's typed arenas.

use crate::value::{ChunkId, ObjectId, StringId, UpvalId, Value};

/// Dynamic symbol payload.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SymbolData {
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

/// Insertion-ordered `Map` entries.
#[derive(Clone, Debug, Default)]
pub struct MapData {
    /// Key-value entries in insertion order.
    pub entries: Vec<(Value, Value)>,
}

/// Insertion-ordered `Set` entries.
#[derive(Clone, Debug, Default)]
pub struct SetData {
    /// Values in insertion order.
    pub entries: Vec<Value>,
}

/// `WeakMap` ephemeron entries.
#[derive(Clone, Debug, Default)]
pub struct WeakMapData {
    /// Weak-key, strong-value entries.
    pub entries: Vec<(Value, Value)>,
}

/// `WeakSet` entries.
#[derive(Clone, Debug, Default)]
pub struct WeakSetData {
    /// Weakly held values.
    pub entries: Vec<Value>,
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
    /// Parsed flag bits, once `PARSED` is set.
    pub flags_bits: u32,
    /// Where the compiled pattern was last cached.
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
