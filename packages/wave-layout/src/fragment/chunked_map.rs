// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A map keyed by arena ids, in chunks of 256 slots.

use crate::{BoxId, FragmentId};

/// Grow a vector by an eighth of its length, at least min entries, so spare room stays small.
fn grow_small<T>(vec: &mut Vec<T>, extra: usize, min: usize) {
    let need = vec.len() + extra;
    if need <= vec.capacity() {
        return;
    }
    let step = (vec.len() / 8).max(min);
    vec.reserve_exact((vec.capacity() + step).max(need) - vec.len());
}

#[cfg(test)]
thread_local! {
    /// How many entries an insert shifted, so a test can count moves within a chunk.
    pub(crate) static INSERT_MOVES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many inserts ran, so a test can read the average shift.
    pub(crate) static INSERT_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// An id that is a place in an arena.
pub(crate) trait ArenaId: Copy {
    fn slot(self) -> u32;
    fn from_slot(slot: u32) -> Option<Self>;
}

impl ArenaId for FragmentId {
    fn slot(self) -> u32 {
        self.index()
    }
    fn from_slot(slot: u32) -> Option<Self> {
        Self::from_index(slot)
    }
}

impl ArenaId for BoxId {
    fn slot(self) -> u32 {
        self.index()
    }
    fn from_slot(slot: u32) -> Option<Self> {
        Self::from_index(slot)
    }
}

/// A map from a fragment or box id to a value, in chunks of 256 arena slots. The ids are dense
/// arena indices, so a chunk and its slot find a value in two loads and no table is copied when
/// the page grows.
#[derive(Debug)]
pub(crate) struct ChunkedMap<V, K = FragmentId> {
    pub(super) chunks: Vec<Option<Box<Chunk<V>>>>,
    /// How many entries are held, so `len` costs no walk over the chunks.
    len: usize,
    key: std::marker::PhantomData<K>,
}

impl<V, K> Default for ChunkedMap<V, K> {
    fn default() -> Self {
        Self {
            chunks: Vec::new(),
            len: 0,
            key: std::marker::PhantomData,
        }
    }
}

#[derive(Debug)]
pub(super) struct Chunk<V> {
    /// The slots that hold an entry; the entries stay sorted by slot.
    present: [u64; 4],
    entries: Vec<V>,
}

/// The slots whose bit is set in the present bitset, in order.
fn slots(present: [u64; 4]) -> impl Iterator<Item = u8> {
    (0..4).flat_map(move |word| {
        let mut bits = present[word];
        std::iter::from_fn(move || {
            if bits == 0 {
                return None;
            }
            let slot = word * 64 + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            Some(slot as u8)
        })
    })
}

impl<V> Chunk<V> {
    fn new() -> Self {
        Self::with_capacity(0)
    }

    fn with_capacity(capacity: usize) -> Self {
        Self {
            present: [0; 4],
            entries: Vec::with_capacity(capacity),
        }
    }

    /// How many present slots come before this one.
    fn rank(&self, slot: usize) -> usize {
        let word = slot >> 6;
        let before: usize = self.present[..word]
            .iter()
            .map(|bits| bits.count_ones() as usize)
            .sum();
        let lower = self.present[word] & ((1u64 << (slot & 63)) - 1);
        before + lower.count_ones() as usize
    }

    fn position(&self, slot: usize) -> Option<usize> {
        if self.present[slot >> 6] & (1u64 << (slot & 63)) == 0 {
            return None;
        }
        Some(self.rank(slot))
    }

    /// Insert an entry, returning whether the slot was empty before.
    fn insert(&mut self, slot: u8, value: V) -> bool {
        let slot = slot as usize;
        if let Some(at) = self.position(slot) {
            self.entries[at] = value;
            return false;
        }
        let at = self.rank(slot);
        #[cfg(test)]
        {
            INSERT_MOVES.with(|moves| moves.set(moves.get() + self.entries.len() - at));
            INSERT_COUNT.with(|count| count.set(count.get() + 1));
        }
        grow_small(&mut self.entries, 1, 1);
        self.entries.insert(at, value);
        self.present[slot >> 6] |= 1u64 << (slot & 63);
        true
    }

    fn remove(&mut self, slot: u8) -> Option<V> {
        let slot = slot as usize;
        let at = self.position(slot)?;
        self.present[slot >> 6] &= !(1u64 << (slot & 63));
        Some(self.entries.remove(at))
    }

    fn retain(&mut self, mut keep: impl FnMut(u8, &mut V) -> bool) -> usize {
        let mut removed = 0;
        for slot in (0..256usize).rev() {
            if self.present[slot >> 6] & (1u64 << (slot & 63)) == 0 {
                continue;
            }
            let at = self.rank(slot);
            if keep(slot as u8, &mut self.entries[at]) {
                continue;
            }
            self.present[slot >> 6] &= !(1u64 << (slot & 63));
            self.entries.remove(at);
            removed += 1;
        }
        removed
    }

    fn iter(&self) -> impl Iterator<Item = (u8, &V)> {
        slots(self.present).zip(self.entries.iter())
    }

    fn iter_mut(&mut self) -> impl Iterator<Item = (u8, &mut V)> {
        slots(self.present).zip(self.entries.iter_mut())
    }
}

/// The chunk at `chunk_index`, made when it is missing.
fn chunk_mut<V>(chunks: &mut Vec<Option<Box<Chunk<V>>>>, chunk_index: usize) -> &mut Chunk<V> {
    if chunk_index >= chunks.len() {
        let extra = chunk_index + 1 - chunks.len();
        grow_small(chunks, extra, 8);
        chunks.resize_with(chunk_index + 1, || None);
    }
    chunks[chunk_index].get_or_insert_with(|| Box::new(Chunk::new()))
}

impl<V, K: ArenaId> ChunkedMap<V, K> {
    pub(crate) fn get(&self, id: K) -> Option<&V> {
        let slot = id.slot();
        let chunk = self.chunks.get((slot >> 8) as usize)?.as_deref()?;
        let at = chunk.position((slot & 255) as usize)?;
        chunk.entries.get(at)
    }

    pub(crate) fn get_mut(&mut self, id: K) -> Option<&mut V> {
        let slot = id.slot();
        let chunk = self.chunks.get_mut((slot >> 8) as usize)?.as_mut()?;
        let at = chunk.position((slot & 255) as usize)?;
        chunk.entries.get_mut(at)
    }

    pub(crate) fn contains_key(&self, id: K) -> bool {
        self.get(id).is_some()
    }

    /// The value of `id`, made with `V::default` when the map has none for it.
    pub(crate) fn get_or_default(&mut self, id: K) -> &mut V
    where
        V: Default,
    {
        let slot = id.slot();
        let slot_in_chunk = (slot & 255) as u8;
        let chunk = chunk_mut(&mut self.chunks, (slot >> 8) as usize);
        if chunk.position(slot_in_chunk as usize).is_none() {
            chunk.insert(slot_in_chunk, V::default());
            self.len += 1;
        }
        let at = chunk
            .position(slot_in_chunk as usize)
            .expect("the slot is there");
        &mut chunk.entries[at]
    }

    pub(crate) fn insert(&mut self, id: K, value: V) {
        let slot = id.slot();
        let added =
            chunk_mut(&mut self.chunks, (slot >> 8) as usize).insert((slot & 255) as u8, value);
        if added {
            self.len += 1;
        }
    }

    pub(crate) fn remove(&mut self, id: K) -> Option<V> {
        let slot = id.slot();
        let chunk_index = (slot >> 8) as usize;
        let chunk = self.chunks.get_mut(chunk_index)?.as_mut()?;
        let removed = chunk.remove((slot & 255) as u8)?;
        if chunk.entries.is_empty() {
            self.chunks[chunk_index] = None;
        }
        self.len -= 1;
        Some(removed)
    }

    /// Every entry, in chunk order. A chunk that holds none has given its memory back.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (K, &V)> + '_ {
        self.chunks
            .iter()
            .enumerate()
            .flat_map(|(chunk_index, chunk)| {
                let base = (chunk_index as u32) << 8;
                chunk.as_ref().into_iter().flat_map(move |chunk| {
                    chunk.iter().map(move |(slot, value)| {
                        let index = base + u32::from(slot);
                        let id = K::from_slot(index).expect("a stored slot has an id");
                        (id, value)
                    })
                })
            })
    }

    /// Every entry, in chunk order, with its value to change.
    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = (K, &mut V)> + '_ {
        self.chunks
            .iter_mut()
            .enumerate()
            .flat_map(|(chunk_index, chunk)| {
                let base = (chunk_index as u32) << 8;
                chunk.iter_mut().flat_map(move |chunk| {
                    chunk.iter_mut().map(move |(slot, value)| {
                        let index = base + u32::from(slot);
                        let id = K::from_slot(index).expect("a stored slot has an id");
                        (id, value)
                    })
                })
            })
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = K> + '_ {
        self.iter().map(|(id, _)| id)
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[cfg(test)]
    pub(crate) fn chunk_count(&self) -> usize {
        self.chunks.iter().flatten().count()
    }

    #[cfg(test)]
    pub(crate) fn heap_bytes(&self) -> usize {
        let chunks = self.chunks.iter().flatten().map(|chunk| {
            std::mem::size_of::<Chunk<V>>() + chunk.entries.capacity() * std::mem::size_of::<V>()
        });
        self.chunks.capacity() * std::mem::size_of::<usize>() + chunks.sum::<usize>()
    }

    /// Take every entry out. Each chunk goes as soon as it was read, so moving them to another
    /// map does not need the memory of both.
    pub(crate) fn into_entries(self) -> impl Iterator<Item = (K, V)> {
        let chunks = (0u32..).step_by(256).zip(self.chunks);
        chunks.flat_map(|(base, chunk)| {
            chunk.into_iter().flat_map(move |chunk| {
                let Chunk { present, entries } = *chunk;
                slots(present).zip(entries).map(move |(slot, value)| {
                    let id = K::from_slot(base + u32::from(slot)).expect("a stored slot has an id");
                    (id, value)
                })
            })
        })
    }

    /// Keep only the entries that `keep` accepts, freeing a chunk that it empties.
    pub(crate) fn retain(&mut self, mut keep: impl FnMut(K, &mut V) -> bool) {
        let mut removed = 0;
        for chunk_index in 0..self.chunks.len() {
            let base = (chunk_index as u32) << 8;
            let Some(chunk) = self.chunks[chunk_index].as_mut() else {
                continue;
            };
            removed += chunk.retain(|slot, value| {
                let id = K::from_slot(base + u32::from(slot)).expect("a stored slot has an id");
                keep(id, value)
            });
            if chunk.entries.is_empty() {
                self.chunks[chunk_index] = None;
            }
        }
        self.len -= removed;
    }

    /// Move each entry to the id that `rename` returns for it and drop it when there is none.
    /// Each old chunk goes as soon as it is read, and a new chunk is made at its final size.
    pub(crate) fn rename(&mut self, rename: impl Fn(K) -> Option<K>) {
        let mut counts: Vec<usize> = Vec::new();
        for (id, _) in self.iter() {
            if let Some(id) = rename(id) {
                let chunk_index = (id.slot() >> 8) as usize;
                if chunk_index >= counts.len() {
                    counts.resize(chunk_index + 1, 0);
                }
                counts[chunk_index] += 1;
            }
        }
        let old = std::mem::take(&mut self.chunks);
        let old_len = old.len();
        self.len = 0;
        let len = counts.len().max(old_len);
        self.chunks = Vec::with_capacity(len);
        self.chunks.resize_with(len, || None);
        for (base, chunk) in (0u32..).step_by(256).zip(old) {
            let Some(chunk) = chunk else {
                continue;
            };
            let Chunk { present, entries } = *chunk;
            for (slot, value) in slots(present).zip(entries) {
                let id = K::from_slot(base + u32::from(slot)).expect("a stored slot has an id");
                let Some(new_id) = rename(id) else {
                    continue;
                };
                let chunk_index = (new_id.slot() >> 8) as usize;
                let capacity = counts[chunk_index].min(256);
                let chunk = self.chunks[chunk_index]
                    .get_or_insert_with(|| Box::new(Chunk::with_capacity(capacity)));
                if chunk.insert((new_id.slot() & 255) as u8, value) {
                    self.len += 1;
                }
            }
        }
    }
}

/// Shrink a vector only when it holds more than an eighth of spare room, since copying it
/// costs about as much as the memory that it gives back.
pub(super) fn trim<T>(vec: &mut Vec<T>) {
    if vec.capacity() > vec.len() + vec.len() / 8 {
        vec.shrink_to_fit();
    }
}
