// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The dense per-node fragment table and the two kinds of slot it holds.

use rustc_hash::FxHashMap;
use wave_dom::NodeId;

#[cfg(test)]
use super::OVERFLOW_TAKES;
use crate::FragmentId;

/// Slots per dense node chunk, one bit of a `u64` each. A chunk lives while a slot of it is in use:
/// the nodes of freed blocks are next to each other, so most of a long page has no chunks.
const NODE_CHUNK_SHIFT: u32 = 6;
pub(super) const NODE_CHUNK_LEN: usize = 1 << NODE_CHUNK_SHIFT;
const NODE_CHUNK_MASK: usize = NODE_CHUNK_LEN - 1;

/// Which of the two per-node fragment tables a slot belongs to: the first fragment of a node that
/// has a box, or the fragment of text and inline elements.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum SlotKind {
    First,
    Inline,
}

/// One chunk of nodes: the fragment and generation of each slot, and bits for the slots in use and
/// for their kind.
#[derive(Debug)]
pub(super) struct NodeChunk {
    fragments: [Option<FragmentId>; NODE_CHUNK_LEN],
    generations: [u8; NODE_CHUNK_LEN],
    kinds: u64,
    used: u64,
    overflow: u64,
}

impl NodeChunk {
    fn new() -> Box<Self> {
        Box::new(Self {
            fragments: [None; NODE_CHUNK_LEN],
            generations: [0; NODE_CHUNK_LEN],
            kinds: 0,
            used: 0,
            overflow: 0,
        })
    }

    fn kind(&self, slot: usize) -> SlotKind {
        if self.kinds & (1u64 << slot) == 0 {
            return SlotKind::First;
        }
        SlotKind::Inline
    }

    fn take(&mut self, slot: usize) -> Option<FragmentId> {
        self.used &= !(1u64 << slot);
        self.generations[slot] = 0;
        self.fragments[slot].take()
    }
}

fn set_overflow_bit(chunks: &mut [Option<Box<NodeChunk>>], index: u32, on: bool) {
    if index == NodeId::OVERFLOW.index() {
        return;
    }
    let bit = 1u64 << (index as usize & NODE_CHUNK_MASK);
    let entry = &mut chunks[index as usize >> NODE_CHUNK_SHIFT];
    if let Some(chunk) = entry.as_deref_mut() {
        chunk.overflow = (chunk.overflow & !bit) | if on { bit } else { 0 };
    }
    let _ = entry.take_if(|chunk| !on && chunk.used == 0 && chunk.overflow == 0);
}

/// One fragment per node and kind, indexed by `NodeId::index()`. `overflow` holds the second kind
/// of a node that has both and `NodeId::OVERFLOW`; a slot keeps its generation, so stale ids miss.
#[derive(Debug, Default)]
pub(super) struct DenseNodeFragments {
    pub(super) chunks: Vec<Option<Box<NodeChunk>>>,
    overflow: FxHashMap<(SlotKind, u32), (u8, FragmentId)>,
    count: usize,
}

impl DenseNodeFragments {
    fn has_overflow_bit(&self, index: usize) -> bool {
        self.chunks
            .get(index >> NODE_CHUNK_SHIFT)
            .and_then(|entry| entry.as_deref())
            .is_some_and(|chunk| chunk.overflow & (1u64 << (index & NODE_CHUNK_MASK)) != 0)
    }

    #[inline]
    pub(super) fn get(&self, kind: SlotKind, node: &NodeId) -> Option<&FragmentId> {
        if *node != NodeId::OVERFLOW {
            let index = node.index() as usize;
            let chunk = self
                .chunks
                .get(index >> NODE_CHUNK_SHIFT)
                .and_then(|entry| entry.as_deref());
            if let Some(chunk) = chunk {
                let slot = index & NODE_CHUNK_MASK;
                if chunk.fragments[slot].is_some()
                    && chunk.generations[slot] == node.generation()
                    && chunk.kind(slot) == kind
                {
                    return chunk.fragments[slot].as_ref();
                }
                if chunk.overflow & (1u64 << slot) != 0 {
                    return self.overflow_get(kind, node);
                }
            }
            return None;
        }
        self.overflow_get(kind, node)
    }

    #[cold]
    #[inline(never)]
    fn overflow_get(&self, kind: SlotKind, node: &NodeId) -> Option<&FragmentId> {
        let (generation, id) = self.overflow.get(&(kind, node.index()))?;
        (*generation == node.generation()).then_some(id)
    }

    pub(super) fn insert(
        &mut self,
        kind: SlotKind,
        node: NodeId,
        id: FragmentId,
    ) -> Option<FragmentId> {
        let index = node.index() as usize;
        let chunk_index = index >> NODE_CHUNK_SHIFT;
        let slot = index & NODE_CHUNK_MASK;
        let generation = node.generation();
        if node != NodeId::OVERFLOW {
            if self.chunks.len() <= chunk_index {
                self.chunks.resize_with(chunk_index + 1, || None);
            }
            let mut old = None;
            if let Some(chunk) = self.chunks[chunk_index].as_deref_mut() {
                let fragment = chunk.fragments[slot];
                let old_generation = chunk.generations[slot];
                let old_kind = chunk.kind(slot);
                if fragment.is_some() && old_generation == generation && old_kind == kind {
                    return chunk.fragments[slot].replace(id);
                }
                old = Some((fragment, old_generation, old_kind));
            }
            let (old, old_generation, old_kind) = old.unwrap_or((None, 0, SlotKind::First));
            if old.is_none() || old_generation != generation {
                // Free or another generation: the map gives up this kind and keeps the other.
                let previous = if !self.has_overflow_bit(index) {
                    None
                } else {
                    self.overflow_take(kind, node)
                };
                if old.is_none() || old_kind != kind {
                    self.count += 1;
                }
                if let Some(old) = old.filter(|_| old_kind != kind) {
                    let key = (old_kind, index as u32);
                    self.overflow.insert(key, (old_generation, old));
                    set_overflow_bit(&mut self.chunks, index as u32, true);
                }
                if self.chunks[chunk_index].is_none() {
                    self.chunks[chunk_index] = Some(NodeChunk::new());
                }
                let Some(chunk) = self.chunks[chunk_index].as_deref_mut() else {
                    return previous;
                };
                let bit = 1u64 << slot;
                chunk.used |= bit;
                if kind == SlotKind::Inline {
                    chunk.kinds |= bit;
                } else {
                    chunk.kinds &= !bit;
                }
                chunk.generations[slot] = generation;
                chunk.fragments[slot] = Some(id);
                return previous;
            }
        }
        // The node has both kinds, or is `OVERFLOW`: this kind is held in the map.
        let before = self.overflow.insert((kind, index as u32), (generation, id));
        set_overflow_bit(&mut self.chunks, index as u32, true);
        self.count += usize::from(before.is_none());
        before
            .filter(|(stored, _)| *stored == generation)
            .map(|(_, old)| old)
    }

    pub(super) fn remove(&mut self, kind: SlotKind, node: &NodeId) -> Option<FragmentId> {
        let index = node.index() as usize;
        if *node != NodeId::OVERFLOW {
            if let Some(entry) = self.chunks.get_mut(index >> NODE_CHUNK_SHIFT) {
                let slot = index & NODE_CHUNK_MASK;
                let chunk = entry.as_deref_mut().filter(|chunk| {
                    chunk.fragments[slot].is_some()
                        && chunk.generations[slot] == node.generation()
                        && chunk.kind(slot) == kind
                });
                if let Some(chunk) = chunk {
                    let removed = chunk.take(slot);
                    if chunk.used == 0 && chunk.overflow == 0 {
                        *entry = None;
                    }
                    self.count -= 1;
                    return removed;
                }
            }
            if !self.has_overflow_bit(index) {
                return None;
            }
        }
        let stored = self.overflow.get(&(kind, index as u32))?.0;
        if stored != node.generation() {
            return None;
        }
        self.overflow_take(kind, *node)
    }

    fn overflow_take(&mut self, kind: SlotKind, node: NodeId) -> Option<FragmentId> {
        #[cfg(test)]
        OVERFLOW_TAKES.with(|count| count.set(count.get() + 1));
        let (generation, id) = self.overflow.remove(&(kind, node.index()))?;
        self.count -= 1;
        let other = [SlotKind::First, SlotKind::Inline][usize::from(kind == SlotKind::First)];
        if !self.overflow.contains_key(&(other, node.index())) {
            set_overflow_bit(&mut self.chunks, node.index(), false);
        }
        (generation == node.generation()).then_some(id)
    }

    pub(super) fn clear(&mut self) {
        self.chunks.clear();
        self.overflow.clear();
        self.count = 0;
    }

    pub(super) fn len(&self) -> usize {
        self.count
    }

    pub(super) fn reserve(&mut self, count: usize) {
        self.chunks.reserve(count.div_ceil(NODE_CHUNK_LEN));
    }

    pub(super) fn shrink_to_fit(&mut self) {
        while matches!(self.chunks.last(), Some(None)) {
            self.chunks.pop();
        }
        self.chunks.shrink_to_fit();
        self.overflow.shrink_to_fit();
    }

    pub(super) fn retain(&mut self, kind: SlotKind, mut keep: impl FnMut(&mut FragmentId) -> bool) {
        let mut count = 0usize;
        for entry in &mut self.chunks {
            let Some(chunk) = entry.as_deref_mut() else {
                continue;
            };
            let mut candidates = match kind {
                SlotKind::Inline => chunk.used & chunk.kinds,
                SlotKind::First => chunk.used & !chunk.kinds,
            };
            while candidates != 0 {
                let slot = candidates.trailing_zeros() as usize;
                candidates &= candidates - 1;
                if !chunk.fragments[slot].as_mut().is_some_and(&mut keep) {
                    chunk.take(slot);
                }
            }
            count += chunk.used.count_ones() as usize;
            chunk.overflow = 0;
        }
        self.overflow
            .retain(|(entry_kind, _), (_, id)| *entry_kind != kind || keep(id));
        for &(_, index) in self.overflow.keys() {
            set_overflow_bit(&mut self.chunks, index, true);
        }
        for entry in &mut self.chunks {
            entry.take_if(|chunk| chunk.used == 0 && chunk.overflow == 0);
        }
        self.count = count + self.overflow.len();
    }

    pub(super) fn iter(&self, kind: SlotKind) -> impl Iterator<Item = (NodeId, FragmentId)> + '_ {
        let dense = self
            .chunks
            .iter()
            .enumerate()
            .filter_map(|(chunk, entry)| Some((chunk * NODE_CHUNK_LEN, entry.as_deref()?)))
            .flat_map(move |(base, chunk)| {
                chunk
                    .fragments
                    .iter()
                    .zip(chunk.generations.iter())
                    .enumerate()
                    .filter(move |(slot, _)| chunk.kind(*slot) == kind)
                    .filter_map(move |(slot, (fragment, &generation))| {
                        let node = NodeId::from_parts((base + slot) as u32, generation)?;
                        Some((node, (*fragment)?))
                    })
            });
        let overflow =
            self.overflow
                .iter()
                .filter_map(move |(&(entry_kind, index), &(generation, id))| {
                    if entry_kind != kind {
                        return None;
                    }
                    NodeId::from_parts(index, generation).map(|node| (node, id))
                });
        dense.chain(overflow)
    }
}
