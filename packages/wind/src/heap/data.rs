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

/// Maximum captured cells stored directly inside a closure slot without a heap allocation.
/// Four covers almost every small closure while keeping `Option<ClosureData>` at 20 bytes.
pub(crate) const INLINE_UPVALS: usize = 4;

/// Cold closure metadata for `with`/`eval` scopes, `[[HomeObject]]`, and multi-arg binds.
/// Boxed out of `ClosureData` so ordinary closures pay neither space nor tracing for them.
#[derive(Clone, Debug)]
pub struct ClosureMeta {
    pub env: Option<ObjectId>,
    pub home: Option<ObjectId>,
    pub upvalues: Box<[UpvalId]>,
}

pub type BoundParts<'a> = (
    ObjectId,
    Option<ObjectId>,
    UpvalId,
    Option<UpvalId>,
    &'a [UpvalId],
);

/// Closure payload stored in the closure arena; the `ChunkId` lives in `ObjHeader::payload`.
/// Ordinary 0-upvalue closures skip allocating a slot altogether (`index == 0`).
#[derive(Clone, Debug)]
pub enum ClosureData {
    Inline([Option<UpvalId>; INLINE_UPVALS]),
    WithHome {
        home: ObjectId,
        ids: [Option<UpvalId>; 3],
    },
    Heap(Box<[UpvalId]>),
    Bound {
        target: ObjectId,
        home: Option<ObjectId>,
        this_cell: UpvalId,
        arg0: Option<UpvalId>,
    },
    Meta(Box<ClosureMeta>),
}

#[cfg(target_pointer_width = "32")]
const _: () = assert!(core::mem::size_of::<Option<ClosureData>>() == 20);

impl Default for ClosureData {
    fn default() -> Self {
        Self::Inline([None; INLINE_UPVALS])
    }
}

impl ClosureData {
    pub fn from_upvalues(upvalues: &[UpvalId]) -> Self {
        if upvalues.len() <= INLINE_UPVALS {
            let mut ids = [None; INLINE_UPVALS];
            for (slot, &upvalue) in ids.iter_mut().zip(upvalues) {
                *slot = Some(upvalue);
            }
            Self::Inline(ids)
        } else {
            Self::Heap(upvalues.into())
        }
    }

    pub fn from_vec(upvalues: Vec<UpvalId>) -> Self {
        if upvalues.len() <= INLINE_UPVALS {
            Self::from_upvalues(&upvalues)
        } else {
            Self::Heap(upvalues.into_boxed_slice())
        }
    }

    pub fn with_home(home: ObjectId, upvalues: &[UpvalId]) -> Self {
        if upvalues.len() <= 3 {
            let mut ids = [None; 3];
            for (slot, &upvalue) in ids.iter_mut().zip(upvalues) {
                *slot = Some(upvalue);
            }
            Self::WithHome { home, ids }
        } else {
            Self::Meta(Box::new(ClosureMeta {
                env: None,
                home: Some(home),
                upvalues: upvalues.into(),
            }))
        }
    }

    pub fn with_meta(
        env: Option<ObjectId>,
        home: Option<ObjectId>,
        upvalues: Vec<UpvalId>,
    ) -> Self {
        if env.is_none() && home.is_none() {
            return Self::from_vec(upvalues);
        }
        if env.is_none()
            && let Some(home) = home
            && upvalues.len() <= 3
        {
            return Self::with_home(home, &upvalues);
        }
        Self::Meta(Box::new(ClosureMeta {
            env,
            home,
            upvalues: upvalues.into_boxed_slice(),
        }))
    }

    pub fn bound(
        target: Option<ObjectId>,
        home: Option<ObjectId>,
        helper: UpvalId,
        this_cell: UpvalId,
        extra: &[UpvalId],
    ) -> Self {
        if extra.len() <= 1
            && let Some(target) = target
        {
            return Self::Bound {
                target,
                home,
                this_cell,
                arg0: extra.first().copied(),
            };
        }
        let mut list = Vec::with_capacity(2 + extra.len());
        list.push(helper);
        list.push(this_cell);
        list.extend_from_slice(extra);
        Self::Meta(Box::new(ClosureMeta {
            env: target,
            home,
            upvalues: list.into_boxed_slice(),
        }))
    }

    #[inline(always)]
    pub fn heap_slice(&self) -> Option<&[UpvalId]> {
        match self {
            Self::Heap(slice) => Some(slice),
            Self::Meta(meta) => Some(&meta.upvalues),
            _ => None,
        }
    }

    #[inline(always)]
    pub fn upval(&self, index: usize) -> Option<UpvalId> {
        match self {
            Self::Inline(ids) => *ids.get(index)?,
            Self::WithHome { ids, .. } => *ids.get(index)?,
            Self::Heap(slice) => slice.get(index).copied(),
            Self::Bound {
                this_cell, arg0, ..
            } => match index {
                1 => Some(*this_cell),
                2 => *arg0,
                _ => None,
            },
            Self::Meta(meta) => meta.upvalues.get(index).copied(),
        }
    }

    #[inline(always)]
    pub fn upval_count(&self) -> usize {
        match self {
            Self::Inline(ids) => {
                let mut n = 0;
                while n < INLINE_UPVALS && ids[n].is_some() {
                    n += 1;
                }
                n
            }
            Self::WithHome { ids, .. } => {
                let mut n = 0;
                while n < 3 && ids[n].is_some() {
                    n += 1;
                }
                n
            }
            Self::Heap(slice) => slice.len(),
            Self::Bound { arg0, .. } => 2 + usize::from(arg0.is_some()),
            Self::Meta(meta) => meta.upvalues.len(),
        }
    }

    #[inline(always)]
    pub fn env(&self) -> Option<ObjectId> {
        match self {
            Self::Bound { target, .. } => Some(*target),
            Self::Meta(meta) => meta.env,
            Self::Inline(_) | Self::WithHome { .. } | Self::Heap(_) => None,
        }
    }

    #[inline(always)]
    pub fn home(&self) -> Option<ObjectId> {
        match self {
            Self::WithHome { home, .. } => Some(*home),
            Self::Bound { home, .. } => *home,
            Self::Meta(meta) => meta.home,
            Self::Inline(_) | Self::Heap(_) => None,
        }
    }

    pub fn set_env(&mut self, env: ObjectId) {
        if let Self::Meta(meta) = self {
            meta.env = Some(env);
            return;
        }
        if let Self::Bound { target, .. } = self {
            *target = env;
            return;
        }
        let home = self.home();
        let upvalues = match self {
            Self::Inline(ids) => ids.iter().flatten().copied().collect(),
            Self::WithHome { ids, .. } => ids.iter().flatten().copied().collect(),
            Self::Heap(slice) => slice.clone(),
            _ => Box::new([]),
        };
        *self = Self::Meta(Box::new(ClosureMeta {
            env: Some(env),
            home,
            upvalues,
        }));
    }

    pub fn set_home(&mut self, home: ObjectId) {
        if let Self::Meta(meta) = self {
            meta.home = Some(home);
            return;
        }
        if let Self::WithHome { home: slot, .. } = self {
            *slot = home;
            return;
        }
        if let Self::Bound { home: slot, .. } = self {
            *slot = Some(home);
            return;
        }
        if let Self::Inline(ids) = self
            && ids[3].is_none()
        {
            let [a, b, c, _] = *ids;
            *self = Self::WithHome {
                home,
                ids: [a, b, c],
            };
            return;
        }
        let env = self.env();
        let upvalues = match self {
            Self::Inline(ids) => ids.iter().flatten().copied().collect(),
            Self::Heap(slice) => slice.clone(),
            _ => Box::new([]),
        };
        *self = Self::Meta(Box::new(ClosureMeta {
            env,
            home: Some(home),
            upvalues,
        }));
    }

    #[inline(always)]
    pub fn bound_parts(&self) -> Option<BoundParts<'_>> {
        match self {
            Self::Bound {
                target,
                home,
                this_cell,
                arg0,
            } => Some((*target, *home, *this_cell, *arg0, &[])),
            Self::Meta(meta) => Some((
                meta.env?,
                meta.home,
                *meta.upvalues.get(1)?,
                None,
                meta.upvalues.get(2..)?,
            )),
            _ => None,
        }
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
        match self {
            Self::Inline(_) | Self::WithHome { .. } | Self::Bound { .. } => 0,
            Self::Heap(upvalues) => upvalues.len() * core::mem::size_of::<UpvalId>(),
            Self::Meta(meta) => {
                core::mem::size_of::<ClosureMeta>()
                    + meta.upvalues.len() * core::mem::size_of::<UpvalId>()
            }
        }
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
