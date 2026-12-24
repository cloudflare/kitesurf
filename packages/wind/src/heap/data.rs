// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Kind-specific payload structs owned by the heap's typed arenas.

use core::num::NonZeroU64;

use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use crate::atom::Atom;
use crate::value::{ChunkId, ElementsId, ObjectId, ShapeId, StringId, UpvalId, Value};

/// Dynamic symbol payload.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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

/// Room in a list that can be used again. Most closures capture fewer variables, and those
/// that capture more are created too rarely for the extra memory to pay off.
const LIST_ROOM: usize = 4;
/// About as many small closures as a program creates between two collections. A burst of more
/// must not keep its memory afterwards.
const MAX_SPARE_LISTS: usize = 8192;

/// The lists of captured variables that dead closures leave behind. Code that keeps creating
/// closures would otherwise spend more time in `malloc` and `free` than on the closures.
#[derive(Clone, Debug, Default)]
pub(crate) struct SpareLists(Vec<Vec<UpvalId>>);

impl SpareLists {
    /// Returns an empty list for `count` captured variables. It stays where it is while the
    /// arena grows, which the interpreter relies on for the function it runs.
    #[inline]
    pub(crate) fn take(&mut self, count: usize) -> Vec<UpvalId> {
        if count == 0 {
            return Vec::new();
        }
        if count <= LIST_ROOM
            && let Some(list) = self.0.pop()
        {
            return list;
        }
        Vec::with_capacity(count.max(LIST_ROOM))
    }

    /// Takes back the list of a closure that was freed. All spare lists have the same room,
    /// so that `take` never has to look for one that is large enough.
    #[inline]
    pub(crate) fn keep(&mut self, mut list: Vec<UpvalId>) {
        if list.capacity() == LIST_ROOM && self.0.len() < MAX_SPARE_LISTS {
            list.clear();
            self.0.push(list);
        }
    }

    /// Between two full collections there are several young ones, which bring new lists. So this
    /// one can leave less behind when the program has stopped creating closures.
    pub(super) fn trim(&mut self) {
        self.0.truncate(MAX_SPARE_LISTS / 8);
        self.0.shrink_to_fit();
    }

    #[cfg(test)]
    pub(super) fn capacity_bytes(&self) -> usize {
        let lists = self.0.len() * LIST_ROOM * size_of::<UpvalId>();
        self.0.capacity() * size_of::<Vec<UpvalId>>() + lists
    }
}

/// Closed upvalue cell.
#[derive(Clone, Copy, Debug, Default)]
pub struct UpvalueCell {
    /// Captured value, or the number of the register that has it while the cell is open. That
    /// leaves one place to look at, whichever of the two a read finds.
    pub value: Value,
    /// The cell still aliases a live register. The VM hands it to the next closure that
    /// captures the register, so it has to outlive the closures that hold it now.
    pub open: bool,
}

impl UpvalueCell {
    /// A cell for the variable that is still in register `slot`. A copy of its value would be
    /// out of date after the next write, so there is none.
    #[inline]
    pub(crate) fn open_at(slot: u32) -> Self {
        Self {
            value: Value::from_i32(slot as i32),
            open: true,
        }
    }
}

/// Backing storage of an ArrayBuffer or SharedArrayBuffer.
#[derive(Clone, Debug)]
enum BufferStore {
    Owned(Vec<u8>),
    Host { len: u32 },
    Detached,
}

impl Default for BufferStore {
    fn default() -> Self {
        Self::Owned(Vec::new())
    }
}

/// ArrayBuffer backing storage. Bytes are either owned here, kept by the host, or detached.
#[derive(Clone, Debug, Default)]
pub struct ArrayBufferData {
    store: BufferStore,
}

impl ArrayBufferData {
    /// Creates backing storage that owns `bytes`.
    pub fn new(bytes: Vec<u8>) -> Self {
        Self {
            store: BufferStore::Owned(bytes),
        }
    }
    /// Creates backing storage whose bytes live on the host with length `len`.
    pub fn host(len: u32) -> Self {
        Self {
            store: BufferStore::Host { len },
        }
    }
    /// Returns the live byte length for owned, host and detached storage.
    #[inline(always)]
    pub fn len(&self) -> usize {
        match &self.store {
            BufferStore::Owned(bytes) => bytes.len(),
            BufferStore::Host { len } => *len as usize,
            BufferStore::Detached => 0,
        }
    }
    /// Returns whether the backing storage is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Returns whether the buffer was detached.
    #[inline(always)]
    pub fn is_detached(&self) -> bool {
        matches!(self.store, BufferStore::Detached)
    }
    /// Returns the owned bytes, or `None` for host-backed and detached buffers.
    #[inline(always)]
    pub fn owned(&self) -> Option<&[u8]> {
        match &self.store {
            BufferStore::Owned(bytes) => Some(bytes),
            _ => None,
        }
    }
    /// Returns the owned bytes for mutation, or `None` for host-backed and detached buffers.
    #[inline(always)]
    pub fn owned_mut(&mut self) -> Option<&mut Vec<u8>> {
        match &mut self.store {
            BufferStore::Owned(bytes) => Some(bytes),
            _ => None,
        }
    }
    /// Updates the cached host length; returns whether it changed.
    pub fn set_host_len(&mut self, len: u32) -> bool {
        if let BufferStore::Host { len: current } = &mut self.store {
            if *current == len {
                return false;
            }
            *current = len;
            return true;
        }
        false
    }
    /// Detaches the buffer and releases its bytes.
    pub fn detach(&mut self) {
        self.store = BufferStore::Detached;
    }
}

/// TypedArray view metadata packed into 16 bytes so `Option<TypedArrayData>` shrinks from 24 to
/// 16 bytes via the `NonZeroU64` niche and hot element get/set needs only two `i64.load`s.
/// `meta` packs `(data: 28b) | ((buffer: 28b) << 28) | ((kind_code: 4b) << 56) | (1 << 63)`
/// where `kind_code == 15` encodes `TYPED_DATA_VIEW` (255) and `0..=11` match `realm::TYPED_*`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct TypedArrayData {
    meta: NonZeroU64,
    /// Packed `(length: u32) | ((byte_offset: u32) << 32)`.
    len_offset: u64,
}

const _: () = assert!(core::mem::size_of::<TypedArrayData>() == 16);
const _: () = assert!(core::mem::size_of::<Option<TypedArrayData>>() == 16);

impl Default for TypedArrayData {
    fn default() -> Self {
        Self::new(None, 0, 0, 0, 0)
    }
}

impl TypedArrayData {
    const SENTINEL: u64 = 1 << 63;
    const ID_MASK: u64 = (1 << 28) - 1;
    const DATA_VIEW_CODE: u64 = 15;

    #[inline(always)]
    pub const fn new(
        buffer: Option<ObjectId>,
        byte_offset: u32,
        length: u32,
        kind: u8,
        data: u32,
    ) -> Self {
        let buf_raw = match buffer {
            Some(id) => id.raw() as u64,
            None => 0,
        };
        debug_assert!((data as u64) <= Self::ID_MASK);
        debug_assert!(buf_raw <= Self::ID_MASK);
        let code = if kind == crate::realm::TYPED_DATA_VIEW {
            Self::DATA_VIEW_CODE
        } else {
            (kind & 0x0F) as u64
        };
        let bits = Self::SENTINEL
            | (data as u64 & Self::ID_MASK)
            | ((buf_raw & Self::ID_MASK) << 28)
            | (code << 56);
        Self {
            meta: match NonZeroU64::new(bits) {
                Some(meta) => meta,
                None => unreachable!(),
            },
            len_offset: (length as u64) | ((byte_offset as u64) << 32),
        }
    }

    /// Raw packed metadata word: `data` in bits 0..28, `buffer` in 28..56, 4-bit kind in 56..60.
    #[inline(always)]
    pub const fn meta_bits(self) -> u64 {
        self.meta.get()
    }

    /// Raw packed `(length: u32) | ((byte_offset: u32) << 32)` word.
    #[inline(always)]
    pub const fn len_offset_bits(self) -> u64 {
        self.len_offset
    }

    #[inline(always)]
    pub const fn buffer(self) -> Option<ObjectId> {
        ObjectId::from_raw(((self.meta.get() >> 28) & Self::ID_MASK) as u32)
    }

    #[inline(always)]
    pub const fn data(self) -> u32 {
        (self.meta.get() & Self::ID_MASK) as u32
    }

    #[inline(always)]
    pub const fn kind(self) -> u8 {
        let code = ((self.meta.get() >> 56) & 0x0F) as u8;
        if code == Self::DATA_VIEW_CODE as u8 {
            crate::realm::TYPED_DATA_VIEW
        } else {
            code
        }
    }

    #[inline(always)]
    pub const fn length(self) -> u32 {
        self.len_offset as u32
    }

    #[inline(always)]
    pub const fn byte_offset(self) -> u32 {
        (self.len_offset >> 32) as u32
    }

    #[inline(always)]
    pub fn set_length(&mut self, length: u32) {
        self.len_offset = (self.len_offset & 0xFFFF_FFFF_0000_0000) | (length as u64);
    }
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
#[derive(Clone, Copy, Debug)]
pub struct ProxyData {
    /// Proxy target value.
    pub target: Value,
    /// Proxy handler value.
    pub handler: Value,
    /// `true` after revocation.
    pub revoked: bool,
    pub(crate) get_kind: u8,
    pub(crate) get_slot: u16,
    pub(crate) handler_shape: ShapeId,
}

const _: () = assert!(core::mem::size_of::<ProxyData>() == 24);

impl ProxyData {
    pub const fn new(target: Value, handler: Value) -> Self {
        Self {
            target,
            handler,
            revoked: false,
            get_kind: 0,
            get_slot: 0,
            handler_shape: ShapeId::EMPTY,
        }
    }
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
    pub(crate) object_shape: Option<ShapeId>,
    pub(crate) match_shape: Option<ShapeId>,
    pub(crate) protocol: Option<(u32, ObjectId, RegExpProtocol)>,
    pub(crate) legacy: Option<(ObjectId, ElementsId)>,
}

/// Bitmask of built-in RegExp protocol members still intact on `RegExp.prototype`.
/// Packed in one byte so `RegExpLookups` keeps its layout inside `Heap`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RegExpProtocol(u8);

impl RegExpProtocol {
    pub(crate) const EXEC: u8 = 1 << 0;
    pub(crate) const REPLACE: u8 = 1 << 1;
    pub(crate) const MATCH: u8 = 1 << 2;
    pub(crate) const SEARCH: u8 = 1 << 3;
    pub(crate) const SPLIT: u8 = 1 << 4;

    pub(crate) const fn from_bits(bits: u8) -> Self {
        Self(bits)
    }

    pub(crate) const fn has(self, bit: u8) -> bool {
        self.0 & bit != 0
    }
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

pub const GEN_FLAG_YIELDSTAR: u8 = 1 << 0;
pub const GEN_FLAG_INITIAL: u8 = 1 << 1;
pub const GEN_FLAG_AWAITING: u8 = 1 << 2;
pub const GEN_PHASE_SHIFT: u8 = 3;
pub const GEN_PHASE_MASK: u8 = 0x7;
pub const GEN_FLAG_ASYNC: u8 = 1 << 6;

/// Cold generator fields allocated only for `yield*`, captures, cold yields, or async queues.
/// Boxing them keeps `GeneratorData` at 32 bytes on wasm32 so async tasks do not grow.
#[derive(Clone, Debug)]
pub struct GenExtra {
    pub yielded: Value,
    pub delegate: Value,
    pub next: Value,
    pub saved_upvalues: Vec<(u16, UpvalId)>,
    pub(crate) queue: Option<super::promise::AsyncQueue>,
}

impl Default for GenExtra {
    fn default() -> Self {
        Self {
            yielded: Value::UNDEFINED,
            delegate: Value::UNDEFINED,
            next: Value::UNDEFINED,
            saved_upvalues: Vec::new(),
            queue: None,
        }
    }
}

/// Generator saved state with hot scalars inline and rare fields boxed in `extra`.
/// Drops the 80-byte metadata prefix in `saved` while keeping the 32-byte wasm32 slot size.
#[derive(Clone, Debug)]
pub struct GeneratorData {
    pub state: GeneratorState,
    pub flags: u8,
    pub argc: u16,
    pub pc: u32,
    pub reg: u16,
    pub closure: Option<ObjectId>,
    pub saved: Vec<Value>,
    pub extra: Option<Box<GenExtra>>,
}

#[cfg(target_pointer_width = "32")]
const _: () = assert!(core::mem::size_of::<GeneratorData>() == 32);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(core::mem::size_of::<Option<GeneratorData>>() == 32);

#[allow(clippy::derivable_impls)]
impl Default for GeneratorData {
    fn default() -> Self {
        Self {
            state: GeneratorState::default(),
            flags: 0,
            argc: 0,
            pc: 0,
            reg: 0,
            closure: None,
            saved: Vec::new(),
            extra: None,
        }
    }
}

impl GeneratorData {
    #[inline]
    pub fn extra_mut(&mut self) -> &mut GenExtra {
        self.extra.get_or_insert_with(Box::default)
    }

    #[inline]
    pub fn has_upvalues(&self) -> bool {
        self.extra
            .as_deref()
            .is_some_and(|extra| !extra.saved_upvalues.is_empty())
    }

    #[inline]
    pub(crate) fn is_async_queue(&self) -> bool {
        self.flags & GEN_FLAG_ASYNC != 0
    }

    #[inline]
    pub fn yielded(&self) -> Value {
        self.extra
            .as_deref()
            .map_or(Value::UNDEFINED, |extra| extra.yielded)
    }

    #[inline]
    pub fn delegate(&self) -> Value {
        self.extra
            .as_deref()
            .map_or(Value::UNDEFINED, |extra| extra.delegate)
    }

    #[inline]
    pub fn next_fn(&self) -> Value {
        self.extra
            .as_deref()
            .map_or(Value::UNDEFINED, |extra| extra.next)
    }
}

/// Mapping cells of a mapped `arguments` object, indexed by element index.
#[derive(Clone, Debug, Default)]
pub struct ArgumentsData {
    /// `Some` only for indices linked to a parameter binding.
    pub map: Vec<Option<UpvalId>>,
}

/// One frame of a kept stack. `offset` holds a bytecode pc until resolved to a source byte
/// offset on read or before the chunk body is freed.
#[derive(Clone, Copy, Debug)]
pub struct StackFrame {
    pub chunk: ChunkId,
    pub offset: u32,
    pub construct: bool,
    pub resolved: bool,
}

/// Stack of an error object: compact until something reads it, since most are never read.
#[derive(Clone, Debug)]
pub enum StackTraceData {
    /// The frames that were running at construction, innermost first, and the message that an error
    /// was constructed with. Other objects have none, and show their message of the first read.
    Frames(SmallVec<[StackFrame; 4]>, Option<StringId>),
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
    const HOLDS_VALUES: bool = false;

    fn buffer_bytes(&self) -> usize {
        match &self.store {
            BufferStore::Owned(bytes) => bytes.capacity(),
            BufferStore::Host { .. } | BufferStore::Detached => 0,
        }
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

impl super::arena::BufferBytes for GeneratorData {
    fn buffer_bytes(&self) -> usize {
        let extra = self.extra.as_deref().map_or(0, |extra| {
            let queue_rest = extra.queue.as_ref().map_or(0, |q| {
                q.bytes() - core::mem::size_of::<super::promise::AsyncQueue>()
            });
            core::mem::size_of::<GenExtra>()
                + extra.saved_upvalues.capacity() * core::mem::size_of::<(u16, UpvalId)>()
                + queue_rest
        });
        self.saved.capacity() * core::mem::size_of::<Value>() + extra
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
            Self::Frames(frames, _) => {
                if frames.spilled() {
                    frames.capacity() * core::mem::size_of::<StackFrame>()
                } else {
                    0
                }
            }
            Self::Text(_) | Self::Override(_) => 0,
        }
    }
}
