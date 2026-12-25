// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Kind-specific payload structs owned by the heap's typed arenas.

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
    /// Captured environment object.
    pub env: Option<ObjectId>,
    /// Captured upvalue cells.
    pub upvalues: Vec<UpvalId>,
    /// `[[HomeObject]]` of a method; arrow and eval closures copy their creator's, as
    /// `super` resolves through the nearest non-arrow function.
    pub home: Option<ObjectId>,
}

#[cfg(target_pointer_width = "32")]
const _: () = assert!(core::mem::size_of::<Option<ClosureData>>() == 20);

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
        Self::alloc_many_cold(count)
    }

    #[cold]
    #[inline(never)]
    fn alloc_many_cold(count: usize) -> Vec<UpvalId> {
        Vec::with_capacity(count.max(LIST_ROOM))
    }

    /// Pops a spare list only when it already has room for at least one more upvalue.
    /// Avoids returning `Vec` from cold helpers, which would spill to the Wasm shadow stack.
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    pub(crate) fn pop_with_room(&mut self) -> Option<Vec<UpvalId>> {
        let has_room = self
            .0
            .last()
            .is_some_and(|list| list.len() < list.capacity());
        if has_room {
            return self.0.pop();
        }
        None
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

    pub(super) fn capacity_bytes(&self) -> usize {
        let lists = self.0.len() * LIST_ROOM * size_of::<UpvalId>();
        self.0.capacity() * size_of::<Vec<UpvalId>>() + lists
    }

    pub(super) fn list_count(&self) -> usize {
        self.0.len()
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
enum BufferKind {
    #[default]
    Owned = 0,
    Host = 1,
    Detached = 2,
}

/// Backing storage of an ArrayBuffer with a 16-byte stride on wasm32.
/// Hot TypedArray accesses borrow `bytes` at offset 0 without checking `kind`.
#[repr(C, align(16))]
#[derive(Clone, Debug, Default)]
pub struct ArrayBufferData {
    pub(crate) bytes: Box<[u8]>,
    host_len: u32,
    kind: BufferKind,
}

#[cfg(target_pointer_width = "32")]
const _: () = assert!(core::mem::size_of::<ArrayBufferData>() == 16);

impl ArrayBufferData {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self {
            bytes: bytes.into_boxed_slice(),
            host_len: 0,
            kind: BufferKind::Owned,
        }
    }

    pub fn host(len: u32) -> Self {
        Self {
            bytes: Box::default(),
            host_len: len,
            kind: BufferKind::Host,
        }
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        match self.kind {
            BufferKind::Owned => self.bytes.len(),
            BufferKind::Host => self.host_len as usize,
            BufferKind::Detached => 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline(always)]
    pub fn is_detached(&self) -> bool {
        self.kind == BufferKind::Detached
    }

    #[inline(always)]
    pub fn owned(&self) -> Option<&[u8]> {
        (self.kind == BufferKind::Owned).then_some(&self.bytes)
    }

    #[inline(always)]
    pub fn owned_mut(&mut self) -> Option<&mut [u8]> {
        (self.kind == BufferKind::Owned).then_some(&mut self.bytes)
    }

    /// Resizes owned storage in place, zero-filling growth and preserving bytes on OOM.
    /// Only resizable and growable ArrayBuffers reach this cold path.
    pub fn resize_owned(&mut self, new_len: usize) -> bool {
        if self.kind != BufferKind::Owned {
            return false;
        }
        let mut vec = core::mem::take(&mut self.bytes).into_vec();
        let current = vec.len();
        if new_len > current && vec.try_reserve_exact(new_len - current).is_err() {
            self.bytes = vec.into_boxed_slice();
            return false;
        }
        vec.resize(new_len, 0);
        self.bytes = vec.into_boxed_slice();
        true
    }

    pub fn set_host_len(&mut self, len: u32) -> bool {
        if self.kind == BufferKind::Host {
            if self.host_len == len {
                return false;
            }
            self.host_len = len;
            return true;
        }
        false
    }

    pub fn detach(&mut self) {
        self.bytes = Box::default();
        self.host_len = 0;
        self.kind = BufferKind::Detached;
    }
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
    /// Where the bytes of the buffer are in their arena. That never changes, and knowing it saves
    /// every access a look at the buffer object.
    pub data: u32,
}

#[derive(Clone, Debug)]
pub struct WeakMapData {
    pub entries: FxHashMap<Value, Value>,
    pub last_key: Value,
    pub last_value: Value,
}

impl Default for WeakMapData {
    fn default() -> Self {
        Self {
            entries: FxHashMap::default(),
            last_key: Value::EMPTY,
            last_value: Value::EMPTY,
        }
    }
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
    pub(crate) trap_slots: [u8; 3],
    pub(crate) handler_shape: ShapeId,
}

const _: () = assert!(core::mem::size_of::<ProxyData>() == 24);

impl ProxyData {
    pub const fn new(target: Value, handler: Value) -> Self {
        Self {
            target,
            handler,
            revoked: false,
            trap_slots: [0xFF; 3],
            handler_shape: ShapeId::EMPTY,
        }
    }

    pub(crate) const fn trap_slot(&self, idx: usize) -> u8 {
        (self.trap_slots[idx >> 1] >> ((idx & 1) * 4)) & 0xF
    }

    pub(crate) fn set_trap_slot(&mut self, idx: usize, slot: u8) {
        let shift = (idx & 1) * 4;
        let byte = &mut self.trap_slots[idx >> 1];
        *byte = (*byte & !(0xF << shift)) | ((slot & 0xF) << shift);
    }
}

/// Names a slot of the compiled-pattern cache. Stamps are unique in the process, because a cloned
/// heap can reach a thread whose cache holds other patterns in the same slots.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CompiledHandle {
    pub slot: u32,
    pub stamp: u32,
}

/// `RegExp` source, flags, and compiled handle, read from and written to `ObjHeader`.
/// Only a view; the fields live inline in the header.
#[derive(Clone, Copy, Debug, Default)]
pub struct RegExpData {
    pub source: StringId,
    pub flags_bits: u16,
    pub compiled: CompiledHandle,
}

impl super::header::ObjHeader {
    #[inline(always)]
    pub(crate) fn regexp_data(&self) -> RegExpData {
        RegExpData {
            source: StringId(self.payload as u32),
            flags_bits: self.aux_u32 as u16,
            compiled: CompiledHandle {
                slot: u32::from((self.aux_u32 >> 16) as u16),
                stamp: (self.payload >> 32) as u32,
            },
        }
    }

    #[inline(always)]
    pub(crate) fn set_regexp(
        &mut self,
        source: StringId,
        flags_bits: u16,
        compiled: CompiledHandle,
    ) {
        self.payload = u64::from(source.0) | (u64::from(compiled.stamp) << 32);
        self.aux_u32 = u32::from(flags_bits) | (u32::from(compiled.slot as u16) << 16);
    }
}

/// Buffered capture-free legacy RegExp statics, flushed lazily on read, capture-bearing
/// write, realm switch, or collection so hot matches avoid heap array writes.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RegExpLegacyPending {
    pub(crate) elements: Option<ElementsId>,
    pub(crate) input: StringId,
    pub(crate) start: u32,
    pub(crate) end: u32,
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
    pub(crate) legacy_pending: RegExpLegacyPending,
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
    pub(crate) const TEST: u8 = 1 << 5;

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
pub const GEN_FLAG_FOR_AWAIT: u8 = 1 << 3;
pub const GEN_PHASE_SHIFT: u8 = 3;
pub const GEN_PHASE_MASK: u8 = 0x7;
pub const GEN_FLAG_ASYNC: u8 = 1 << 6;
pub const GEN_FLAG_INLINE_THIS: u8 = 1 << 7;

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
    /// Decodes the receiver stored in `pc` for zero-argument unstarted generators so they
    /// avoid allocating a `saved` buffer; zero stands for `undefined` and nonzero is an object.
    #[inline(always)]
    pub fn inline_this(&self) -> Option<Value> {
        if self.flags & GEN_FLAG_INLINE_THIS == 0 {
            return None;
        }
        Some(match ObjectId::from_raw(self.pc) {
            Some(id) => Value::from_object(id),
            None => Value::UNDEFINED,
        })
    }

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
        self.bytes.len()
    }
}

impl super::arena::BufferBytes for TypedArrayData {}

impl super::arena::BufferBytes for crate::bigint::BigInt {
    fn buffer_bytes(&self) -> usize {
        self.magnitude().limb_bytes()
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
