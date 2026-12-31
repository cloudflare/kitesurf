// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Kind-specific payload structs owned by the heap's typed arenas.

use core::sync::atomic::{AtomicU16, Ordering};
use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::collections::{FxHashMap, FxHashSet};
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
#[derive(Clone, Copy, Debug, Default)]
pub struct ClosureData {
    /// Captured environment object.
    pub env: Option<ObjectId>,
    /// `[[HomeObject]]` of a method; arrow and eval closures copy their creator's, as
    /// `super` resolves through the nearest non-arrow function.
    pub home: Option<ObjectId>,
    /// Handle into `Heap::upval_lists` for captured upvalue cells.
    pub upvalues: super::upval_slab::UpvalListId,
}

const _: () = crate::platform::assert_size_32::<Option<ClosureData>>(12);

/// Packed 8-byte upvalue cell so `Option<UpvalueCell>` stays 8 bytes inside `Arena`.
/// Closed values XOR `TAG_DEAD` (nonzero top 16 bits); open slots store `(1 << 47) | slot`.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpvalueCell(core::num::NonZeroU64);

const _: () = assert!(core::mem::size_of::<Option<UpvalueCell>>() == 8);

impl Default for UpvalueCell {
    #[inline(always)]
    fn default() -> Self {
        Self::closed(Value::UNDEFINED)
    }
}

impl UpvalueCell {
    const NICHE: u64 = crate::value::TAG_DEAD;
    const OPEN_BIT: u64 = 1 << 47;
    const CLOSED_MIN: u64 = 1 << 48;

    /// Encodes a closed JavaScript value; no live `Value` has top 16 bits `TAG_DEAD`.
    /// XORing `TAG_DEAD` keeps top 16 bits nonzero so `Option<UpvalueCell>` uses zero as `None`.
    #[inline(always)]
    pub fn closed(value: Value) -> Self {
        let bits = value.to_bits() ^ Self::NICHE;
        debug_assert!(bits >= Self::CLOSED_MIN, "live value cannot use TAG_DEAD");
        Self(core::num::NonZeroU64::new(bits).expect("closed upvalue bits nonzero"))
    }

    /// Encodes an open cell aliasing live register `slot` with top 16 bits zero.
    /// Bit 47 keeps the value nonzero for slot 0 without colliding with any closed value.
    #[inline(always)]
    pub(crate) fn open_at(slot: u32) -> Self {
        let bits = Self::OPEN_BIT | u64::from(slot);
        Self(core::num::NonZeroU64::new(bits).expect("open bit is nonzero"))
    }

    /// Reports whether the cell still aliases a live register rather than holding a value.
    /// Open cells have top 16 bits zero while every closed value has nonzero top 16 bits.
    #[inline(always)]
    pub(crate) fn is_open(self) -> bool {
        self.0.get() < Self::CLOSED_MIN
    }

    /// Returns the live register index when the cell is open, else `None`.
    /// Keeps open-slot decoding to one comparison and one truncation.
    #[inline(always)]
    pub(crate) fn open_slot(self) -> Option<u32> {
        let raw = self.0.get();
        (raw < Self::CLOSED_MIN).then_some(raw as u32)
    }

    /// Extracts the register index after the caller has already established `self.is_open()`.
    /// Avoids a redundant tag check on the slow open-upvalue branch of `GetUpval`/`SetUpval`.
    #[inline(always)]
    pub(crate) fn slot_unchecked(self) -> usize {
        debug_assert!(self.is_open());
        self.0.get() as u32 as usize
    }

    /// Returns the stored JavaScript value when the cell is closed, else `None`.
    /// Single comparison rejects open cells and one XOR recovers the canonical `Value`.
    #[inline(always)]
    pub(crate) fn closed_value(self) -> Option<Value> {
        let raw = self.0.get();
        (raw >= Self::CLOSED_MIN).then_some(Value::from_bits(raw ^ Self::NICHE))
    }

    /// Decodes a closed value, returning `Value::UNDEFINED` if called on an open cell.
    /// Used on paths like bound-function arguments that only ever hold closed cells.
    #[inline(always)]
    pub(crate) fn value(self) -> Value {
        self.closed_value().unwrap_or(Value::UNDEFINED)
    }
}

pub(crate) const LAZY_BUFFER_MIN: usize = 256 * 1024;
pub(crate) const LAZY_COMMIT_STEP: usize = 256 * 1024;
pub(crate) const LAZY_MISS_COMMIT: u16 = 1024;
pub(crate) const MAX_ARRAY_BUFFER_BYTES: u32 = i32::MAX as u32;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
enum BufferKind {
    #[default]
    Owned = 0,
    Host = 1,
    Detached = 2,
    LazyZero = 3,
}

/// Backing storage of an ArrayBuffer with a 16-byte stride on wasm32.
/// Hot TypedArray accesses borrow `bytes` at offset 0 without checking `kind`.
#[repr(C, align(16))]
#[derive(Debug, Default)]
pub struct ArrayBufferData {
    pub(crate) bytes: Box<[u8]>,
    logical_len: u32,
    kind: BufferKind,
    lazy_misses: AtomicU16,
}

const _: () = crate::platform::assert_size_32::<ArrayBufferData>(16);

impl Clone for ArrayBufferData {
    fn clone(&self) -> Self {
        Self {
            bytes: self.bytes.clone(),
            logical_len: self.logical_len,
            kind: self.kind,
            lazy_misses: AtomicU16::new(self.lazy_misses.load(Ordering::Relaxed)),
        }
    }
}

impl ArrayBufferData {
    #[inline(always)]
    pub fn new(bytes: Vec<u8>) -> Self {
        Self {
            bytes: bytes.into_boxed_slice(),
            logical_len: 0,
            kind: BufferKind::Owned,
            lazy_misses: AtomicU16::new(0),
        }
    }

    pub fn host(len: u32) -> Self {
        Self {
            bytes: Box::default(),
            logical_len: len,
            kind: BufferKind::Host,
            lazy_misses: AtomicU16::new(0),
        }
    }

    pub fn lazy_zero(len: u32) -> Self {
        if len == 0 {
            return Self::new(Vec::new());
        }
        Self {
            bytes: Box::default(),
            logical_len: len,
            kind: BufferKind::LazyZero,
            lazy_misses: AtomicU16::new(0),
        }
    }

    pub fn lazy_zero_with_prefix(mut prefix: Vec<u8>, logical_len: u32) -> Self {
        if prefix.len() >= logical_len as usize {
            prefix.truncate(logical_len as usize);
            return Self::new(prefix);
        }
        Self {
            bytes: prefix.into_boxed_slice(),
            logical_len,
            kind: BufferKind::LazyZero,
            lazy_misses: AtomicU16::new(0),
        }
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        match self.kind {
            BufferKind::Owned => self.bytes.len(),
            BufferKind::Host | BufferKind::LazyZero => self.logical_len as usize,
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
    pub fn is_owned(&self) -> bool {
        self.kind == BufferKind::Owned
    }

    #[inline(always)]
    pub fn is_local(&self) -> bool {
        matches!(self.kind, BufferKind::Owned | BufferKind::LazyZero)
    }

    #[inline(always)]
    pub fn is_lazy(&self) -> bool {
        self.kind == BufferKind::LazyZero
    }

    #[inline(always)]
    pub fn lazy_logical_bytes(&self) -> u64 {
        if self.kind == BufferKind::LazyZero {
            u64::from(self.logical_len)
        } else {
            0
        }
    }

    /// Advances the miss counter on fast miss paths and saturates at `LAZY_MISS_COMMIT`.
    /// Returning `true` at 1,024 hands off once to the slow path, which resets and commits.
    #[inline(always)]
    pub fn bump_lazy_miss(&self) -> bool {
        let next = self.lazy_misses.load(Ordering::Relaxed).saturating_add(1);
        self.lazy_misses
            .store(next.min(LAZY_MISS_COMMIT), Ordering::Relaxed);
        next >= LAZY_MISS_COMMIT
    }

    /// Advances and resets the miss counter on slow paths, returning `true` at `LAZY_MISS_COMMIT`.
    /// Covers fast-miss handoffs (already at 1,024) and direct slow accesses (`Float16`, `BigInt`).
    #[inline(always)]
    pub fn take_lazy_miss(&self) -> bool {
        if self.kind != BufferKind::LazyZero {
            return false;
        }
        let next = self.lazy_misses.load(Ordering::Relaxed).saturating_add(1);
        if next >= LAZY_MISS_COMMIT {
            self.lazy_misses.store(0, Ordering::Relaxed);
            true
        } else {
            self.lazy_misses.store(next, Ordering::Relaxed);
            false
        }
    }

    #[inline(always)]
    pub fn owned(&self) -> Option<&[u8]> {
        (self.kind == BufferKind::Owned).then_some(&self.bytes)
    }

    #[inline(always)]
    pub fn owned_mut(&mut self) -> Option<&mut [u8]> {
        (self.kind == BufferKind::Owned).then_some(&mut self.bytes)
    }

    #[inline(always)]
    pub fn committed(&self) -> Option<&[u8]> {
        self.is_local().then_some(&self.bytes)
    }

    #[inline(always)]
    pub fn committed_mut(&mut self) -> Option<&mut [u8]> {
        self.is_local().then_some(&mut self.bytes)
    }

    #[inline(always)]
    pub fn committed_len(&self) -> usize {
        self.bytes.len()
    }

    pub fn read_bytes(&self, start: usize, out: &mut [u8]) -> bool {
        if !self.is_local() || start.checked_add(out.len()) > Some(self.len()) {
            return false;
        }
        let take = self.bytes.len().saturating_sub(start).min(out.len());
        if take > 0 {
            out[..take].copy_from_slice(&self.bytes[start..start + take]);
        }
        out[take..].fill(0);
        true
    }

    pub fn commit_plan(&self, need_end: usize) -> Option<(usize, usize, usize)> {
        if self.kind != BufferKind::LazyZero
            || need_end <= self.bytes.len()
            || need_end > self.logical_len as usize
        {
            return None;
        }
        let old_len = self.bytes.len();
        let logical = self.logical_len as usize;
        let need_aligned = need_end.next_multiple_of(LAZY_COMMIT_STEP);
        let mut target = if old_len == 0 {
            need_aligned.min(logical)
        } else {
            let step = (old_len / 2).max(LAZY_COMMIT_STEP);
            let grown = old_len
                .saturating_add(step)
                .next_multiple_of(LAZY_COMMIT_STEP);
            grown.max(need_aligned).min(logical)
        };
        if logical.saturating_sub(target) < LAZY_COMMIT_STEP {
            target = logical;
        }
        Some((self.bytes.as_ptr() as usize, old_len, target))
    }

    pub fn commit_to(&mut self, new_len: usize) -> bool {
        if self.kind != BufferKind::LazyZero || new_len <= self.bytes.len() {
            return true;
        }
        if new_len > self.logical_len as usize {
            return false;
        }
        if self.bytes.is_empty() {
            let Some(bytes) = crate::heap::try_alloc_zeroed_bytes(new_len) else {
                return false;
            };
            self.bytes = bytes.into_boxed_slice();
        } else {
            let mut vec = core::mem::take(&mut self.bytes).into_vec();
            if vec.try_reserve_exact(new_len - vec.len()).is_err() {
                self.bytes = vec.into_boxed_slice();
                return false;
            }
            vec.resize(new_len, 0);
            self.bytes = vec.into_boxed_slice();
        }
        self.lazy_misses.store(0, Ordering::Relaxed);
        if new_len == self.logical_len as usize {
            self.kind = BufferKind::Owned;
            self.logical_len = 0;
        }
        true
    }

    pub fn ensure_committed_local(&mut self, need_end: usize) -> bool {
        if let Some((_, _, target)) = self.commit_plan(need_end) {
            let min_end = need_end.next_multiple_of(8).min(self.len());
            self.commit_to(target)
                || (min_end != target && self.commit_to(min_end))
                || (min_end > need_end && self.commit_to(need_end))
        } else {
            true
        }
    }

    pub fn write_need_end(&self, start: usize, src: &[u8]) -> Option<usize> {
        let end = start.checked_add(src.len())?;
        if !self.is_local() || end > self.len() {
            return None;
        }
        if end <= self.bytes.len() {
            return Some(0);
        }
        let tail_offset = self.bytes.len().saturating_sub(start);
        let need = src[tail_offset..]
            .iter()
            .rposition(|&b| b != 0)
            .map_or(0, |i| start + tail_offset + i + 1);
        Some(need)
    }

    pub fn write_into_committed(&mut self, start: usize, src: &[u8]) {
        let copy_len = src.len().min(self.bytes.len().saturating_sub(start));
        if copy_len > 0 {
            self.bytes[start..start + copy_len].copy_from_slice(&src[..copy_len]);
        }
    }

    pub fn copy_within_need_end(&self, src: usize, dst: usize, len: usize) -> Option<usize> {
        if !self.is_local()
            || src.checked_add(len) > Some(self.len())
            || dst.checked_add(len) > Some(self.len())
        {
            return None;
        }
        if src >= self.bytes.len() {
            return Some(0);
        }
        let active = (self.bytes.len() - src).min(len);
        let need = dst + active;
        Some(if need > self.bytes.len() { need } else { 0 })
    }

    pub fn copy_within_committed(&mut self, src: usize, dst: usize, len: usize) {
        let committed = self.bytes.len();
        if len == 0 || dst >= committed {
            return;
        }
        if src >= committed {
            self.bytes[dst..dst.saturating_add(len).min(committed)].fill(0);
            return;
        }
        let copy_len = (committed - src).min(len).min(committed - dst);
        self.bytes.copy_within(src..src + copy_len, dst);
        let zero_end = dst.saturating_add(len).min(committed);
        if dst + copy_len < zero_end {
            self.bytes[dst + copy_len..zero_end].fill(0);
        }
    }

    /// Resizes owned storage in place, zero-filling growth and preserving bytes on OOM.
    /// Only resizable and growable ArrayBuffers reach this cold path.
    pub fn resize_owned(&mut self, new_len: usize) -> bool {
        if !self.is_local() || new_len > MAX_ARRAY_BUFFER_BYTES as usize {
            return false;
        }
        if self.kind == BufferKind::LazyZero {
            if new_len <= self.bytes.len() {
                if new_len == 0 {
                    self.bytes = Box::default();
                } else {
                    let mut vec = core::mem::take(&mut self.bytes).into_vec();
                    vec.truncate(new_len);
                    self.bytes = vec.into_boxed_slice();
                }
                self.logical_len = 0;
                self.kind = BufferKind::Owned;
                self.lazy_misses.store(0, Ordering::Relaxed);
                return true;
            }
            if new_len >= LAZY_BUFFER_MIN {
                self.logical_len = new_len as u32;
                return true;
            }
            let prev = self.logical_len;
            self.logical_len = new_len as u32;
            let ok = self.commit_to(new_len);
            if !ok {
                self.logical_len = prev;
            }
            return ok;
        }
        let current = self.bytes.len();
        if new_len > current && new_len >= LAZY_BUFFER_MIN && new_len - current >= LAZY_BUFFER_MIN {
            self.logical_len = new_len as u32;
            self.kind = BufferKind::LazyZero;
            self.lazy_misses.store(0, Ordering::Relaxed);
            return true;
        }
        let mut vec = core::mem::take(&mut self.bytes).into_vec();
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
            if self.logical_len == len {
                return false;
            }
            self.logical_len = len;
            return true;
        }
        false
    }

    pub fn detach(&mut self) {
        self.bytes = Box::default();
        self.logical_len = 0;
        self.kind = BufferKind::Detached;
        self.lazy_misses.store(0, Ordering::Relaxed);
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

/// Sentinel index terminating a `FinalizationRegistryData` token chain.
const NO_REG_SLOT: u32 = u32::MAX;

/// `FinalizationRegistry` registrations indexed by `unregister_token` for O(1) unregister.
#[derive(Clone, Debug, Default)]
pub struct FinalizationRegistryData {
    /// Strongly held cleanup callback, kept out of the object's properties
    /// so page script can neither read nor replace it.
    pub cleanup: Value,
    /// Registered cleanup cells (unregistered entries are tombstoned with `target = EMPTY`).
    pub registrations: Vec<FinalizationRegistration>,
    pub(crate) ready: alloc::collections::VecDeque<FinalizationRegistration>,
    /// Intrusive next-slot chain parallel to `registrations` for cells sharing a token.
    pub(crate) next_same_token: Vec<u32>,
    /// Maps each active `unregister_token` to `(head_slot, active_count)` in `registrations`.
    pub(crate) token_heads: crate::collections::FxHashMap<Value, (u32, u32)>,
    /// Counts how many entries in `ready` carry each `unregister_token`.
    pub(crate) ready_token_counts: crate::collections::FxHashMap<Value, u32>,
    /// Number of tombstoned entries currently in `registrations`.
    pub(crate) tombstones: usize,
    /// Set while the registry waits in `Heap::pending_finalizations`,
    /// so each registry has at most one queued cleanup job.
    pub queued: bool,
}

impl FinalizationRegistryData {
    fn clear_if_matching(slot: &mut FinalizationRegistration, token: Value) -> bool {
        if slot.target.is_empty() || !Value::same_value_zero(slot.unregister_token, token) {
            return false;
        }
        slot.target = Value::EMPTY;
        slot.held = Value::EMPTY;
        slot.unregister_token = Value::UNDEFINED;
        true
    }

    /// Removes all registrations and queued ready cells matching `token`.
    pub(crate) fn unregister(&mut self, token: Value) -> bool {
        let mut removed = false;
        if self.next_same_token.len() != self.registrations.len() {
            self.rebuild_indexes();
        }
        if let Some((mut idx, _)) = self.token_heads.remove(&token) {
            while idx != NO_REG_SLOT {
                let slot_idx = idx as usize;
                idx = self
                    .next_same_token
                    .get(slot_idx)
                    .copied()
                    .unwrap_or(NO_REG_SLOT);
                if let Some(slot) = self.registrations.get_mut(slot_idx)
                    && Self::clear_if_matching(slot, token)
                {
                    self.tombstones += 1;
                    removed = true;
                }
            }
            if self.tombstones > 64 && self.tombstones * 2 >= self.registrations.len() {
                self.registrations.retain(|r| !r.target.is_empty());
                self.tombstones = 0;
                self.rebuild_indexes();
            }
        }
        if self.ready_token_counts.remove(&token).is_some() {
            let before = self.ready.len();
            self.ready
                .retain(|r| !Value::same_value_zero(r.unregister_token, token));
            removed |= self.ready.len() < before;
        }
        removed
    }

    /// Pops the next ready cleanup cell and keeps `ready_token_counts` consistent.
    pub(crate) fn pop_ready(&mut self) -> Option<FinalizationRegistration> {
        let cell = self.ready.pop_front()?;
        if !cell.unregister_token.is_undefined()
            && let Some(count) = self.ready_token_counts.get_mut(&cell.unregister_token)
        {
            if *count <= 1 {
                self.ready_token_counts.remove(&cell.unregister_token);
            } else {
                *count -= 1;
            }
        }
        Some(cell)
    }

    /// Rebuilds both token indexes from `registrations` and `ready`.
    pub(crate) fn rebuild_indexes(&mut self) -> bool {
        self.token_heads.clear();
        self.ready_token_counts.clear();
        self.next_same_token.clear();
        for (i, reg) in self.registrations.iter().enumerate() {
            if reg.target.is_empty() || reg.unregister_token.is_undefined() {
                self.next_same_token.push(NO_REG_SLOT);
                continue;
            }
            let token = reg.unregister_token;
            let existing = self.token_heads.get(&token).copied();
            self.next_same_token
                .push(existing.map_or(NO_REG_SLOT, |(head, _)| head));
            let count = existing.map_or(1, |(_, c)| c.saturating_add(1));
            self.token_heads.insert(token, (i as u32, count));
        }
        for cell in &self.ready {
            let token = cell.unregister_token;
            if token.is_undefined() {
                continue;
            }
            if let Some(count) = self.ready_token_counts.get_mut(&token) {
                *count = count.saturating_add(1);
            } else {
                self.ready_token_counts.insert(token, 1);
            }
        }
        true
    }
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
    pub(crate) groups: u8,
    pub(crate) last_paren: (u32, u32),
    pub(crate) caps: [(u32, u32); 9],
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
    pub(crate) const MATCH_ALL: u8 = 1 << 6;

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
    // True while an unparked async frame executes so GC skips stale `saved` slots without
    // zeroing them on resume; reset on the next suspend or completion.
    pub saved_stale: bool,
    pub closure: Option<ObjectId>,
    pub saved: Vec<Value>,
    pub extra: Option<Box<GenExtra>>,
}

const _: () = {
    crate::platform::assert_size_32::<GeneratorData>(32);
    crate::platform::assert_size_32::<Option<GeneratorData>>(32);
};

#[allow(clippy::derivable_impls)]
impl Default for GeneratorData {
    fn default() -> Self {
        Self {
            state: GeneratorState::default(),
            flags: 0,
            argc: 0,
            pc: 0,
            reg: 0,
            saved_stale: false,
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

impl super::arena::BufferBytes for ClosureData {}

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
            + self.next_same_token.capacity() * core::mem::size_of::<u32>()
            + self.token_heads.capacity() * (core::mem::size_of::<(Value, (u32, u32))>() + 1)
            + self.ready_token_counts.capacity() * (core::mem::size_of::<(Value, u32)>() + 1)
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

#[cfg(test)]
mod tests {
    use super::UpvalueCell;
    use crate::value::Value;

    #[test]
    fn upvalue_cell_packs_open_and_all_value_kinds_in_eight_bytes() {
        assert_eq!(core::mem::size_of::<UpvalueCell>(), 8);
        assert_eq!(core::mem::size_of::<Option<UpvalueCell>>(), 8);
        for slot in [0u32, 1, 42, u32::MAX] {
            let cell = UpvalueCell::open_at(slot);
            assert!(cell.is_open());
            assert_eq!(cell.open_slot(), Some(slot));
            assert_eq!(cell.slot_unchecked(), slot as usize);
            assert_eq!(cell.closed_value(), None);
        }
        let values = [
            Value::UNDEFINED,
            Value::NULL,
            Value::FALSE,
            Value::TRUE,
            Value::EMPTY,
            Value::ZERO,
            Value::from_i32(-1),
            Value::from_i32(i32::MIN),
            Value::from_i32(i32::MAX),
            Value::from_f64(0.0),
            Value::from_f64(-0.0),
            Value::from_f64(1.5),
            Value::from_f64(f64::NAN),
            Value::from_f64(f64::INFINITY),
            Value::from_f64(f64::NEG_INFINITY),
            Value::from_bits(crate::value::TAG_STRING | 1),
            Value::from_bits(crate::value::TAG_SYMBOL | 1),
            Value::from_bits(crate::value::TAG_BIGINT | 1),
            Value::from_bits(crate::value::TAG_OBJECT | 1),
        ];
        for v in values {
            let cell = UpvalueCell::closed(v);
            assert!(!cell.is_open());
            assert_eq!(cell.open_slot(), None);
            assert_eq!(cell.closed_value(), Some(v));
            assert_eq!(cell.value(), v);
        }
        let mut arena = crate::heap::Arena::<UpvalueCell>::new();
        let id = arena.alloc_raw(UpvalueCell::open_at(0));
        assert_eq!(arena.get_raw(id).and_then(|c| c.open_slot()), Some(0));
        *arena.get_raw_mut_same_bytes(id).expect("cell") =
            UpvalueCell::closed(Value::from_f64(0.0));
        assert_eq!(
            arena.get_raw(id).and_then(|c| c.closed_value()),
            Some(Value::from_f64(0.0))
        );
        let _ = arena.free_raw(id);
        assert!(arena.get_raw(id).is_none());
    }
}
