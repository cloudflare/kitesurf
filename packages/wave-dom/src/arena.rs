// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::mem::size_of;

use crate::{NodeId, NodeKind, TreeLinks};

/// Target byte budget for each arena chunk.
pub const CHUNK_TARGET_BYTES: usize = 64 * 1024;

#[derive(Debug)]
enum Slot<T> {
    Occupied(T),
    Vacant { next_free: Option<u32> },
}

/// Chunked arena with an O(1) intrusive free list; the first chunk grows progressively.
#[derive(Debug)]
pub struct ChunkedArena<T> {
    chunks: Vec<Vec<Slot<T>>>,
    free_head: Option<u32>,
    slots_allocated: usize,
    live_count: usize,
}

impl<T> ChunkedArena<T> {
    /// Byte size of one arena slot, for size assertions at the call sites.
    pub(crate) const SLOT_BYTES: usize = size_of::<Slot<T>>();

    /// Largest power-of-two slot count per chunk that fits within [`CHUNK_TARGET_BYTES`].
    pub const CHUNK_LEN: usize = {
        let raw = match CHUNK_TARGET_BYTES.checked_div(size_of::<Slot<T>>()) {
            Some(count) => count,
            None => CHUNK_TARGET_BYTES,
        };
        if raw <= 1 {
            1
        } else {
            1usize << (usize::BITS - 1 - raw.leading_zeros())
        }
    };

    const CHUNK_SHIFT: u32 = Self::CHUNK_LEN.trailing_zeros();
    const CHUNK_MASK: usize = Self::CHUNK_LEN - 1;

    /// Create an empty arena with power-of-two chunks sized to the target budget.
    pub fn new() -> Self {
        Self {
            chunks: Vec::new(),
            free_head: None,
            slots_allocated: 0,
            live_count: 0,
        }
    }

    /// Allocate a slot for `value` and return its zero-based index.
    pub fn alloc(&mut self, value: T) -> u32 {
        if let Some(index) = self.free_head {
            let vacant = match self.slot_mut(index) {
                Some(Slot::Vacant { next_free }) => Some(*next_free),
                _ => None,
            };
            if let Some(next_free) = vacant {
                if let Some(slot) = self.slot_mut(index) {
                    *slot = Slot::Occupied(value);
                }
                self.free_head = next_free;
                self.live_count += 1;
                return index;
            }
        }
        self.push_fresh(value)
    }

    /// Free the slot at `index`, returning its value when it was occupied.
    pub fn free(&mut self, index: u32) -> Option<T> {
        let free_head = self.free_head;
        let slot = self.slot_mut(index)?;
        if matches!(slot, Slot::Vacant { .. }) {
            return None;
        }
        let previous = std::mem::replace(
            slot,
            Slot::Vacant {
                next_free: free_head,
            },
        );
        self.free_head = Some(index);
        self.live_count -= 1;
        match previous {
            Slot::Occupied(value) => Some(value),
            Slot::Vacant { .. } => None,
        }
    }

    /// Borrow the value at `index` when it is occupied.
    #[inline]
    pub fn get(&self, index: u32) -> Option<&T> {
        let (chunk_index, offset) = self.locate(index);
        match self.chunks.get(chunk_index)?.get(offset)? {
            Slot::Occupied(value) => Some(value),
            Slot::Vacant { .. } => None,
        }
    }

    /// Mutably borrow the value at `index` when it is occupied.
    #[inline]
    pub fn get_mut(&mut self, index: u32) -> Option<&mut T> {
        let (chunk_index, offset) = self.locate(index);
        match self.chunks.get_mut(chunk_index)?.get_mut(offset)? {
            Slot::Occupied(value) => Some(value),
            Slot::Vacant { .. } => None,
        }
    }

    /// Total number of slots ever issued by this arena.
    pub fn len(&self) -> usize {
        self.slots_allocated
    }

    /// Whether no slots have been issued since construction or `clear`.
    pub fn is_empty(&self) -> bool {
        self.slots_allocated == 0
    }

    /// Number of currently occupied slots.
    pub fn live_count(&self) -> usize {
        self.live_count
    }

    /// Number of allocated chunks.
    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Drop all values and chunks and reset the arena.
    pub fn clear(&mut self) {
        self.chunks.clear();
        self.free_head = None;
        self.slots_allocated = 0;
        self.live_count = 0;
    }

    #[inline]
    fn locate(&self, index: u32) -> (usize, usize) {
        let index = index as usize;
        (index >> Self::CHUNK_SHIFT, index & Self::CHUNK_MASK)
    }

    fn slot_mut(&mut self, index: u32) -> Option<&mut Slot<T>> {
        let (chunk_index, offset) = self.locate(index);
        self.chunks.get_mut(chunk_index)?.get_mut(offset)
    }

    fn push_fresh(&mut self, value: T) -> u32 {
        let index = u32::try_from(self.slots_allocated)
            .expect("ChunkedArena slot index space is exhausted");
        let chunk_index = self.slots_allocated >> Self::CHUNK_SHIFT;
        let offset = self.slots_allocated & Self::CHUNK_MASK;
        if offset == 0 {
            let capacity = if self.chunks.is_empty() {
                Self::CHUNK_LEN.min(32)
            } else {
                Self::CHUNK_LEN
            };
            self.chunks.push(Vec::with_capacity(capacity));
        }
        let chunk = &mut self.chunks[chunk_index];
        debug_assert!(chunk.len() < Self::CHUNK_LEN);
        if chunk_index == 0 && chunk.len() == chunk.capacity() && chunk.len() < Self::CHUNK_LEN {
            let target = chunk.capacity().saturating_mul(2).min(Self::CHUNK_LEN);
            chunk.reserve_exact(target - chunk.len());
        }
        chunk.push(Slot::Occupied(value));
        self.slots_allocated += 1;
        self.live_count += 1;
        index
    }
}

impl<T> Default for ChunkedArena<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// Arena for node links. The generation lives in each `TreeLinks`, so a slot costs 24 bytes.
#[derive(Debug)]
pub struct NodeArena {
    chunks: Vec<Vec<TreeLinks>>,
    free_head: Option<u32>,
    slots_allocated: usize,
    live_count: usize,
}

impl NodeArena {
    /// Largest power-of-two slot count per chunk that fits within [`CHUNK_TARGET_BYTES`].
    pub const CHUNK_LEN: usize = {
        let raw = CHUNK_TARGET_BYTES / size_of::<TreeLinks>();
        if raw <= 1 {
            1
        } else {
            1usize << (usize::BITS - 1 - raw.leading_zeros())
        }
    };

    const CHUNK_SHIFT: u32 = Self::CHUNK_LEN.trailing_zeros();
    const CHUNK_MASK: usize = Self::CHUNK_LEN - 1;

    /// Create an empty node arena.
    pub fn new() -> Self {
        Self {
            chunks: Vec::new(),
            free_head: None,
            slots_allocated: 0,
            live_count: 0,
        }
    }

    /// Allocate a node slot for `value`, preserving the generation of a reused slot.
    pub fn alloc(&mut self, mut value: TreeLinks) -> u32 {
        if let Some(index) = self.free_head {
            let vacant = self.slot_mut(index).and_then(|slot| {
                if !slot.vacant {
                    return None;
                }
                let next_free = slot.parent.map(NodeId::index);
                value.generation = slot.generation;
                value.vacant = false;
                *slot = value;
                Some(next_free)
            });
            if let Some(next_free) = vacant {
                self.free_head = next_free;
                self.live_count += 1;
                return index;
            }
        }
        self.push_fresh(value)
    }

    /// Allocate a slot without consuming the free list.
    pub(crate) fn alloc_fresh(&mut self, value: TreeLinks) -> u32 {
        self.push_fresh(value)
    }

    /// Free the slot at `index`, returning its links and bumping its generation.
    pub fn free(&mut self, index: u32) -> Option<TreeLinks> {
        let free_head = self.free_head;
        let slot = self.slot_mut(index)?;
        if slot.vacant {
            return None;
        }
        let current = slot.generation;
        let retired = current == u8::MAX;
        let next_generation = if retired {
            u8::MAX
        } else {
            current.saturating_add(1).max(1)
        };
        let mut vacant = TreeLinks::new(NodeKind::Document);
        vacant.generation = next_generation;
        vacant.vacant = true;
        vacant.parent = free_head.and_then(NodeId::from_index);
        let previous = std::mem::replace(slot, vacant);
        if !retired {
            self.free_head = Some(index);
        }
        self.live_count -= 1;
        Some(previous)
    }

    /// Return the current generation counter for `index`.
    #[inline]
    pub fn generation(&self, index: u32) -> Option<u8> {
        let (chunk_index, offset) = self.locate(index);
        self.chunks
            .get(chunk_index)?
            .get(offset)
            .map(|l| l.generation)
    }

    /// Borrow the links at `index` when the slot is occupied.
    #[inline]
    pub fn get(&self, index: u32) -> Option<&TreeLinks> {
        let (chunk_index, offset) = self.locate(index);
        let slot = self.chunks.get(chunk_index)?.get(offset)?;
        (!slot.vacant).then_some(slot)
    }

    /// Mutably borrow the links at `index` when the slot is occupied.
    #[inline]
    pub fn get_mut(&mut self, index: u32) -> Option<&mut TreeLinks> {
        let (chunk_index, offset) = self.locate(index);
        let slot = self.chunks.get_mut(chunk_index)?.get_mut(offset)?;
        (!slot.vacant).then_some(slot)
    }

    /// Total number of slots ever issued by this arena.
    pub fn len(&self) -> usize {
        self.slots_allocated
    }

    /// Whether no slots have been issued since construction or `clear`.
    pub fn is_empty(&self) -> bool {
        self.slots_allocated == 0
    }

    /// Number of currently occupied slots.
    pub fn live_count(&self) -> usize {
        self.live_count
    }

    /// Number of allocated chunks.
    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Drop all slots and chunks and reset the arena.
    pub fn clear(&mut self) {
        self.chunks.clear();
        self.free_head = None;
        self.slots_allocated = 0;
        self.live_count = 0;
    }

    #[inline]
    fn locate(&self, index: u32) -> (usize, usize) {
        let index = index as usize;
        (index >> Self::CHUNK_SHIFT, index & Self::CHUNK_MASK)
    }

    fn slot_mut(&mut self, index: u32) -> Option<&mut TreeLinks> {
        let (chunk_index, offset) = self.locate(index);
        self.chunks.get_mut(chunk_index)?.get_mut(offset)
    }

    fn push_fresh(&mut self, value: TreeLinks) -> u32 {
        let index =
            u32::try_from(self.slots_allocated).expect("NodeArena slot index space is exhausted");
        let chunk_index = self.slots_allocated >> Self::CHUNK_SHIFT;
        let offset = self.slots_allocated & Self::CHUNK_MASK;
        if offset == 0 {
            let capacity = if self.chunks.is_empty() {
                Self::CHUNK_LEN.min(32)
            } else {
                Self::CHUNK_LEN
            };
            self.chunks.push(Vec::with_capacity(capacity));
        }
        let chunk = &mut self.chunks[chunk_index];
        debug_assert!(chunk.len() < Self::CHUNK_LEN);
        if chunk_index == 0 && chunk.len() == chunk.capacity() && chunk.len() < Self::CHUNK_LEN {
            let target = chunk.capacity().saturating_mul(2).min(Self::CHUNK_LEN);
            chunk.reserve_exact(target - chunk.len());
        }
        chunk.push(value);
        self.slots_allocated += 1;
        self.live_count += 1;
        index
    }
}

impl Default for NodeArena {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::ChunkedArena;

    #[test]
    fn first_chunk_starts_small_for_small_arenas() {
        let mut arena = ChunkedArena::<u32>::new();
        for value in 0..10 {
            let index = arena.alloc(value);
            assert_eq!(index, value);
        }
        assert_eq!(arena.chunk_count(), 1);
        assert!(arena.chunks[0].capacity() <= 32);
        assert!(arena.chunks[0].capacity() < ChunkedArena::<u32>::CHUNK_LEN);
        assert_eq!(arena.get(9), Some(&9));
    }

    #[test]
    fn first_chunk_grows_to_full_and_transitions_across_chunks() {
        let mut arena = ChunkedArena::<u32>::new();
        let chunk_len = ChunkedArena::<u32>::CHUNK_LEN;
        let total = chunk_len * 2 + 5;
        for value in 0..total {
            let index = arena.alloc(value as u32);
            assert_eq!(index as usize, value);
        }
        assert_eq!(arena.chunk_count(), 3);
        assert_eq!(arena.chunks[0].len(), chunk_len);
        assert_eq!(arena.chunks[1].len(), chunk_len);
        assert_eq!(arena.chunks[2].len(), 5);
        assert_eq!(arena.chunks[1].capacity(), chunk_len);
        assert_eq!(arena.chunks[2].capacity(), chunk_len);
        for value in [0, chunk_len - 1, chunk_len, chunk_len * 2 - 1, total - 1] {
            assert_eq!(arena.get(value as u32), Some(&(value as u32)));
        }
    }

    #[test]
    fn allocates_across_multiple_chunks() {
        let mut arena = ChunkedArena::<u32>::new();
        let chunk_len = ChunkedArena::<u32>::CHUNK_LEN;
        assert!(chunk_len.is_power_of_two());
        let total = chunk_len + 1;
        for value in 0..total {
            let index = arena.alloc(value as u32);
            assert_eq!(index as usize, value);
        }
        assert_eq!(arena.chunk_count(), 2);
        assert_eq!(arena.len(), total);
        assert_eq!(arena.live_count(), total);
        assert_eq!(arena.get(0), Some(&0));
        let last_index = chunk_len as u32;
        assert_eq!(arena.get(last_index), Some(&(chunk_len as u32)));
    }

    #[test]
    fn free_list_reuses_slots_and_rejects_stale_indexes() {
        let mut arena = ChunkedArena::new();
        let first = arena.alloc(10_u32);
        let second = arena.alloc(20_u32);
        assert_eq!(arena.free(first), Some(10));
        assert_eq!(arena.free(first), None);
        assert_eq!(arena.get(first), None);
        assert_eq!(arena.live_count(), 1);
        let reused = arena.alloc(30_u32);
        assert_eq!(reused, first);
        assert_eq!(arena.get(reused), Some(&30));
        assert_eq!(arena.len(), 2);
        assert_eq!(arena.live_count(), 2);
        assert_eq!(arena.get(second), Some(&20));
        assert_eq!(arena.get(999), None);
        assert_eq!(arena.free(999), None);
    }

    #[test]
    fn get_mut_updates_occupied_slot() {
        let mut arena = ChunkedArena::new();
        let index = arena.alloc(1_u32);
        if let Some(value) = arena.get_mut(index) {
            *value = 7;
        }
        assert_eq!(arena.get(index), Some(&7));
    }

    #[test]
    fn clear_drops_values_and_chunks() {
        let mut arena = ChunkedArena::new();
        let index = arena.alloc(String::from("value"));
        assert_eq!(arena.get(index).map(String::as_str), Some("value"));
        arena.clear();
        assert_eq!(arena.len(), 0);
        assert_eq!(arena.live_count(), 0);
        assert_eq!(arena.chunk_count(), 0);
        assert!(arena.is_empty());
        assert_eq!(arena.get(index), None);
    }
}
