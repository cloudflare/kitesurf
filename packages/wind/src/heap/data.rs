// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Kind-specific payload structs owned by the heap's typed arenas.


/// Dynamic symbol payload.
pub struct SymbolData {
    /// The host remembers this symbol by its id, so the id must not go to another symbol.
    pub(crate) pinned: bool,
    /// Optional description string.
    pub description: Option<StringId>,
    /// `true` for `Symbol.for` registry symbols.
    pub registered: bool,
}

/// Closure data stored in the closure arena.
pub struct ClosureData {
    /// Captured environment object.
    pub env: Option<ObjectId>,
}
}

}

pub struct ArrayBufferData {
}

impl ArrayBufferData {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self {
        }
    }
    pub fn host(len: u32) -> Self {
        Self {
        }
    }
    #[inline(always)]
    pub fn len(&self) -> usize {
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    #[inline(always)]
    pub fn is_detached(&self) -> bool {
    }
    #[inline(always)]
    pub fn owned(&self) -> Option<&[u8]> {
    }
    #[inline(always)]
        }
    }
    pub fn set_host_len(&mut self, len: u32) -> bool {
                return false;
            }
            return true;
        }
        false
    }
    pub fn detach(&mut self) {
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
}

pub struct WeakMapData {
}

/// `WeakSet` entries.
#[derive(Clone, Debug, Default)]
pub struct WeakSetData {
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
    /// Registered cleanup cells (unregistered entries are tombstoned with `target = EMPTY`).
    pub registrations: Vec<FinalizationRegistration>,
    /// Intrusive next-slot chain parallel to `registrations` for cells sharing a token.
    pub(crate) next_same_token: Vec<u32>,
    /// Maps each active `unregister_token` to `(head_slot, active_count)` in `registrations`.
    /// Counts how many entries in `ready` carry each `unregister_token`.
    /// Number of tombstoned entries currently in `registrations`.
    pub(crate) tombstones: usize,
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
pub struct ProxyData {
    /// Proxy target value.
    pub target: Value,
    /// Proxy handler value.
    pub handler: Value,
    /// `true` after revocation.
    pub revoked: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RegExpData {
    pub source: StringId,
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

pub struct GeneratorData {
    pub state: GeneratorState,
    pub saved: Vec<Value>,
/// Mapping cells of a mapped `arguments` object, indexed by element index.
#[derive(Clone, Debug, Default)]
pub struct ArgumentsData {
    /// `Some` only for indices linked to a parameter binding.
    pub map: Vec<Option<UpvalId>>,
}

#[derive(Clone, Copy, Debug)]
pub struct StackFrame {
    pub chunk: ChunkId,
    pub offset: u32,
    pub construct: bool,
}

    /// The frames that were running at construction, innermost first, and the message that an error
    /// was constructed with. Other objects have none, and show their message of the first read.
    Frames(SmallVec<[StackFrame; 4]>, Option<StringId>),
    /// Value assigned through the stack setter.
    Override(Value),

impl super::arena::BufferBytes for SymbolData {}


impl super::arena::BufferBytes for UpvalueCell {}

impl super::arena::BufferBytes for ArrayBufferData {
    fn buffer_bytes(&self) -> usize {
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
