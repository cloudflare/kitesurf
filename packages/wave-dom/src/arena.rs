// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::mem::size_of;

use crate::{NodeId, NodeKind, TreeLinks};

/// Target byte budget for each arena chunk.
pub const CHUNK_TARGET_BYTES: usize = 16 * 1024;

/// Sentinel for an empty free list; a valid arena index never reaches it.
const NO_FREE: u32 = u32::MAX;

#[derive(Debug)]
enum Slot<T> {
    Occupied(T),
    Vacant { next_free: u32 },
}

/// Power-of-two chunked slot storage shared by both arenas.
#[derive(Debug)]
struct ChunkStore<T> {
    chunks: Vec<Vec<T>>,
    slots_allocated: u32,
}

impl<T> ChunkStore<T> {
    /// Largest power-of-two slot count per chunk that fits within [`CHUNK_TARGET_BYTES`].
    const CHUNK_LEN: usize = {
        let raw = match CHUNK_TARGET_BYTES.checked_div(size_of::<T>()) {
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

    fn new() -> Self {
        Self {
            chunks: Vec::new(),
            slots_allocated: 0,
        }
    }

    #[inline(always)]
    fn locate(index: u32) -> (usize, usize) {
        let index = index as usize;
        (index >> Self::CHUNK_SHIFT, index & Self::CHUNK_MASK)
    }

    #[inline(always)]
    fn get(&self, index: u32) -> Option<&T> {
        let (chunk_index, offset) = Self::locate(index);
        self.chunks.get(chunk_index)?.get(offset)
    }

    #[inline(always)]
    fn get_mut(&mut self, index: u32) -> Option<&mut T> {
        let (chunk_index, offset) = Self::locate(index);
        self.chunks.get_mut(chunk_index)?.get_mut(offset)
    }

    #[cold]
    #[inline(never)]
    fn exhausted() -> ! {
        panic!("ChunkStore slot index space is exhausted");
    }

    #[cold]
    #[inline(never)]
    fn missing_chunk() -> ! {
        panic!("ChunkStore has no chunk after starting one");
    }

    fn push(&mut self, value: T) -> u32 {
        let index = self.slots_allocated;
        if index == u32::MAX {
            Self::exhausted();
        }
        let offset = index as usize & Self::CHUNK_MASK;
        if offset == 0 {
            let capacity = if self.chunks.is_empty() {
                self.chunks.reserve_exact(8);
                Self::CHUNK_LEN.min(32)
            } else {
                Self::CHUNK_LEN
            };
            self.chunks.push(Vec::with_capacity(capacity));
        }
        let Some(chunk) = self.chunks.last_mut() else {
            Self::missing_chunk();
        };
        debug_assert!(chunk.len() == offset && offset < Self::CHUNK_LEN);
        if offset == chunk.capacity() {
            // Only the progressive first chunk is below full size when it fills up.
            let target = chunk.capacity().saturating_mul(4).min(Self::CHUNK_LEN);
            chunk.reserve_exact(target - offset);
        }
        chunk.push(value);
        self.slots_allocated = index + 1;
        index
    }
}

/// Chunked arena with an O(1) intrusive free list; the first chunk grows progressively.
#[derive(Debug)]
pub struct ChunkedArena<T> {
    store: ChunkStore<Slot<T>>,
    free_head: u32,
    live_count: u32,
}

impl<T> ChunkedArena<T> {
    /// Largest power-of-two slot count per chunk that fits within [`CHUNK_TARGET_BYTES`].
    pub const CHUNK_LEN: usize = ChunkStore::<Slot<T>>::CHUNK_LEN;

    /// Create an empty arena with power-of-two chunks sized to the target budget.
    pub fn new() -> Self {
        Self {
            store: ChunkStore::new(),
            free_head: NO_FREE,
            live_count: 0,
        }
    }

    /// Allocate a slot for `value` and return its zero-based index.
    pub fn alloc(&mut self, value: T) -> u32 {
        let index = self.free_head;
        if index != NO_FREE {
            if let Some(slot) = self.store.get_mut(index) {
                let next_free = match &*slot {
                    Slot::Vacant { next_free } => Some(*next_free),
                    Slot::Occupied(_) => None,
                };
                if let Some(next_free) = next_free {
                    *slot = Slot::Occupied(value);
                    self.free_head = next_free;
                    self.live_count += 1;
                    return index;
                }
            }
        }
        self.push_fresh(value)
    }

    /// Free the slot at `index`, returning its value when it was occupied.
    pub fn free(&mut self, index: u32) -> Option<T> {
        let free_head = self.free_head;
        let slot = self.store.get_mut(index)?;
        if matches!(slot, Slot::Vacant { .. }) {
            return None;
        }
        let previous = std::mem::replace(
            slot,
            Slot::Vacant {
                next_free: free_head,
            },
        );
        self.free_head = index;
        self.live_count -= 1;
        match previous {
            Slot::Occupied(value) => Some(value),
            Slot::Vacant { .. } => None,
        }
    }

    /// Borrow the value at `index` when it is occupied.
    #[inline(always)]
    pub fn get(&self, index: u32) -> Option<&T> {
        match self.store.get(index)? {
            Slot::Occupied(value) => Some(value),
            Slot::Vacant { .. } => None,
        }
    }

    /// Mutably borrow the value at `index` when it is occupied.
    #[inline(always)]
    pub fn get_mut(&mut self, index: u32) -> Option<&mut T> {
        match self.store.get_mut(index)? {
            Slot::Occupied(value) => Some(value),
            Slot::Vacant { .. } => None,
        }
    }

    /// Total number of slots ever issued by this arena.
    pub fn len(&self) -> usize {
        self.store.slots_allocated as usize
    }

    /// Whether no slots have been issued since construction or `clear`.
    pub fn is_empty(&self) -> bool {
        self.store.slots_allocated == 0
    }

    /// Number of currently occupied slots.
    pub fn live_count(&self) -> usize {
        self.live_count as usize
    }

    /// Number of allocated chunks.
    pub fn chunk_count(&self) -> usize {
        self.store.chunks.len()
    }

    /// Drop all values and chunks and reset the arena.
    pub fn clear(&mut self) {
        self.store.chunks.clear();
        self.store.slots_allocated = 0;
        self.free_head = NO_FREE;
        self.live_count = 0;
    }

    fn push_fresh(&mut self, value: T) -> u32 {
        let index = self.store.push(Slot::Occupied(value));
        self.live_count += 1;
        index
    }
}

impl<T> Default for ChunkedArena<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// Arena whose vacant slots hold `T::default()`, so a slot is exactly `size_of::<T>()` bytes.
#[derive(Debug)]
pub struct ElementArena<T> {
    chunks: Vec<Box<[T]>>,
    occupied: Vec<u64>,
    free_list: Vec<u32>,
    slots_allocated: u32,
    live_count: u32,
}

impl<T: Default> ElementArena<T> {
    /// Byte size of one arena slot, for size assertions at the call sites.
    pub(crate) const SLOT_BYTES: usize = size_of::<T>();

    pub fn new() -> Self {
        Self {
            chunks: Vec::new(),
            occupied: Vec::new(),
            free_list: Vec::new(),
            slots_allocated: 0,
            live_count: 0,
        }
    }

    #[inline(always)]
    fn bit(index: u32) -> (usize, u64) {
        (index as usize >> 6, 1u64 << (index & 63))
    }

    #[inline(always)]
    fn is_occupied(&self, index: u32) -> bool {
        let (word, bit) = Self::bit(index);
        self.occupied.get(word).is_some_and(|bits| bits & bit != 0)
    }

    fn set_occupied(&mut self, index: u32) {
        let (word, bit) = Self::bit(index);
        if word == self.occupied.len() {
            self.occupied.push(0);
        }
        self.occupied[word] |= bit;
    }

    pub fn alloc(&mut self, value: T) -> u32 {
        if let Some(index) = self.free_list.pop() {
            let (chunk_index, offset) = ChunkStore::<T>::locate(index);
            self.chunks[chunk_index][offset] = value;
            self.set_occupied(index);
            self.live_count += 1;
            return index;
        }
        self.push_fresh(value)
    }

    pub fn free(&mut self, index: u32) -> Option<T> {
        if !self.is_occupied(index) {
            return None;
        }
        let (chunk_index, offset) = ChunkStore::<T>::locate(index);
        let (word, bit) = Self::bit(index);
        self.occupied[word] &= !bit;
        self.free_list.push(index);
        self.live_count -= 1;
        Some(std::mem::take(&mut self.chunks[chunk_index][offset]))
    }

    #[inline(always)]
    pub fn get(&self, index: u32) -> Option<&T> {
        if !self.is_occupied(index) {
            return None;
        }
        let (chunk_index, offset) = ChunkStore::<T>::locate(index);
        self.chunks.get(chunk_index)?.get(offset)
    }

    #[inline(always)]
    pub fn get_mut(&mut self, index: u32) -> Option<&mut T> {
        if !self.is_occupied(index) {
            return None;
        }
        let (chunk_index, offset) = ChunkStore::<T>::locate(index);
        self.chunks.get_mut(chunk_index)?.get_mut(offset)
    }

    /// Total number of slots ever issued by this arena.
    pub fn len(&self) -> usize {
        self.slots_allocated as usize
    }

    pub fn is_empty(&self) -> bool {
        self.slots_allocated == 0
    }

    pub fn live_count(&self) -> usize {
        self.live_count as usize
    }

    fn push_fresh(&mut self, value: T) -> u32 {
        let index = self.slots_allocated;
        if index == u32::MAX {
            ChunkStore::<T>::exhausted();
        }
        let (chunk_index, offset) = ChunkStore::<T>::locate(index);
        if offset == 0 {
            let chunk = std::iter::repeat_with(T::default).take(ChunkStore::<T>::CHUNK_LEN);
            self.chunks.push(chunk.collect());
        }
        self.chunks[chunk_index][offset] = value;
        self.set_occupied(index);
        self.slots_allocated = index + 1;
        self.live_count += 1;
        index
    }
}

impl<T: Default> Default for ElementArena<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// Arena for node links. The generation lives in each `TreeLinks`, so a slot costs 24 bytes.
#[derive(Debug)]
pub struct NodeArena {
    store: ChunkStore<TreeLinks>,
    free_head: u32,
    live_count: u32,
}

impl NodeArena {
    /// Largest power-of-two slot count per chunk that fits within [`CHUNK_TARGET_BYTES`].
    pub const CHUNK_LEN: usize = ChunkStore::<TreeLinks>::CHUNK_LEN;

    /// Create an empty node arena.
    pub fn new() -> Self {
        Self {
            store: ChunkStore::new(),
            free_head: NO_FREE,
            live_count: 0,
        }
    }

    /// Allocate a node slot for `value`, preserving the generation of a reused slot.
    pub fn alloc(&mut self, mut value: TreeLinks) -> u32 {
        let index = self.free_head;
        if index != NO_FREE {
            if let Some(slot) = self.store.get_mut(index) {
                if slot.vacant {
                    let next_free = slot.parent.map_or(NO_FREE, NodeId::index);
                    value.generation = slot.generation;
                    value.vacant = false;
                    *slot = value;
                    self.free_head = next_free;
                    self.live_count += 1;
                    return index;
                }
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
        let slot = self.store.get_mut(index)?;
        if slot.vacant {
            return None;
        }
        let retired = slot.generation == u8::MAX;
        let next_generation = slot.generation.saturating_add(1).max(1);
        let mut vacant = TreeLinks::new(NodeKind::Document);
        vacant.generation = next_generation;
        vacant.vacant = true;
        vacant.parent = NodeId::from_index(free_head);
        let previous = std::mem::replace(slot, vacant);
        if !retired {
            self.free_head = index;
        }
        self.live_count -= 1;
        Some(previous)
    }

    /// Return the current generation counter for `index`.
    #[inline(always)]
    pub fn generation(&self, index: u32) -> Option<u8> {
        self.store.get(index).map(|l| l.generation)
    }

    /// Borrow the links at `index` when the slot is occupied.
    #[inline(always)]
    pub fn get(&self, index: u32) -> Option<&TreeLinks> {
        self.store.get(index).filter(|slot| !slot.vacant)
    }

    /// Mutably borrow the links at `index` when the slot is occupied.
    #[inline(always)]
    pub fn get_mut(&mut self, index: u32) -> Option<&mut TreeLinks> {
        self.store.get_mut(index).filter(|slot| !slot.vacant)
    }

    /// Total number of slots ever issued by this arena.
    pub fn len(&self) -> usize {
        self.store.slots_allocated as usize
    }

    /// Whether a vacant slot is ready for reuse without growing the arena.
    #[inline]
    pub fn has_free_slot(&self) -> bool {
        self.free_head != NO_FREE
    }

    /// Whether no slots have been issued since construction or `clear`.
    pub fn is_empty(&self) -> bool {
        self.store.slots_allocated == 0
    }

    /// Number of currently occupied slots.
    pub fn live_count(&self) -> usize {
        self.live_count as usize
    }

    /// Number of allocated chunks.
    pub fn chunk_count(&self) -> usize {
        self.store.chunks.len()
    }

    /// Drop all slots and chunks and reset the arena.
    pub fn clear(&mut self) {
        self.store.chunks.clear();
        self.store.slots_allocated = 0;
        self.free_head = NO_FREE;
        self.live_count = 0;
    }

    fn push_fresh(&mut self, value: TreeLinks) -> u32 {
        let index = self.store.push(value);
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
    use super::{ChunkStore, ChunkedArena, ElementArena, CHUNK_TARGET_BYTES};

    #[test]
    fn first_chunk_starts_small_for_small_arenas() {
        let mut arena = ChunkedArena::<u32>::new();
        for value in 0..10 {
            let index = arena.alloc(value);
            assert_eq!(index, value);
        }
        assert_eq!(arena.chunk_count(), 1);
        assert!(arena.store.chunks[0].capacity() <= 32);
        assert!(arena.store.chunks[0].capacity() < ChunkedArena::<u32>::CHUNK_LEN);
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
        assert_eq!(arena.store.chunks[0].len(), chunk_len);
        assert_eq!(arena.store.chunks[1].len(), chunk_len);
        assert_eq!(arena.store.chunks[2].len(), 5);
        assert_eq!(arena.store.chunks[1].capacity(), chunk_len);
        assert_eq!(arena.store.chunks[2].capacity(), chunk_len);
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

    const _: () = {
        assert!(
            std::mem::size_of::<[u32; ChunkStore::<u32>::CHUNK_LEN]>()
                == ChunkStore::<u32>::CHUNK_LEN * std::mem::size_of::<u32>()
        );
        assert!(
            std::mem::size_of::<
                [style::data::ElementDataWrapper;
                    ChunkStore::<style::data::ElementDataWrapper>::CHUNK_LEN],
            >() == ChunkStore::<style::data::ElementDataWrapper>::CHUNK_LEN
                * std::mem::size_of::<style::data::ElementDataWrapper>()
        );
        assert!(
            ChunkStore::<style::data::ElementDataWrapper>::CHUNK_LEN
                * std::mem::size_of::<style::data::ElementDataWrapper>()
                <= CHUNK_TARGET_BYTES
        );
    };

    #[test]
    fn element_arena_allocates_and_frees() {
        let mut arena = ElementArena::<u32>::new();
        let first = arena.alloc(10);
        let second = arena.alloc(20);
        assert_eq!((first, second), (0, 1));
        assert_eq!(arena.get(first), Some(&10));
        assert_eq!(arena.len(), 2);
        assert_eq!(arena.free(first), Some(10));
        assert_eq!(arena.len(), 2);
        assert_eq!(arena.get(first), None);
        assert_eq!(arena.free(first), None);
        let reused = arena.alloc(30);
        assert_eq!(reused, first);
        assert_eq!(arena.get(reused), Some(&30));
        assert!(!arena.is_empty());
        assert_eq!(arena.live_count(), 2);
    }

    #[test]
    fn element_arena_vacant_and_out_of_range_get_none() {
        let mut arena = ElementArena::<u32>::new();
        let index = arena.alloc(4);
        assert_eq!(arena.free(index), Some(4));
        assert_eq!(arena.get(index), None);
        assert_eq!(arena.get_mut(index), None);
        assert_eq!(arena.get(index + 1), None);
        assert_eq!(arena.get(u32::MAX), None);
        assert_eq!(arena.free(index + 1), None);
    }

    #[test]
    fn element_arena_reuse_order_matches_chunked_arena() {
        let mut arena = ElementArena::<u32>::new();
        let mut reference = ChunkedArena::<u32>::new();
        let mut live = Vec::new();
        let mut state = 0x1234_5678u32;
        for step in 0..2000u32 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            if state % 3 == 0 && !live.is_empty() {
                let pick = (state >> 8) as usize % live.len();
                let index = live.swap_remove(pick);
                assert_eq!(arena.free(index), reference.free(index));
            } else {
                let index = arena.alloc(step);
                assert_eq!(index, reference.alloc(step));
                live.push(index);
            }
            for index in [live.first().copied().unwrap_or(0), step % 7] {
                assert_eq!(arena.get(index), reference.get(index));
            }
            assert_eq!(arena.live_count(), reference.live_count());
        }
    }

    #[test]
    fn element_arena_free_releases_value() {
        use std::rc::Rc;
        let mut arena = ElementArena::<Option<Rc<u32>>>::new();
        let value = Rc::new(7);
        let index = arena.alloc(Some(Rc::clone(&value)));
        assert_eq!(Rc::strong_count(&value), 2);
        let freed = arena.free(index);
        assert_eq!(Rc::strong_count(&value), 2);
        drop(freed);
        assert_eq!(Rc::strong_count(&value), 1);
        assert_eq!(arena.get(index), None);
    }
}
