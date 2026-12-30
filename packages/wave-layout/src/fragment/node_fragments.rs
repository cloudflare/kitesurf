// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The dense per-node fragment table and the two kinds of slot it holds.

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

type SecondEntry = (SlotKind, u8, FragmentId);
type SecondSlot = Option<SecondEntry>;
type Keep<'a> = &'a mut dyn FnMut(&mut FragmentId) -> bool;

/// One chunk of nodes: the fragment and generation of each slot, and bits for the slots in use and
/// for their kind. `second` holds the other kind of a node, made only for chunks that have one.
#[derive(Debug)]
pub(super) struct NodeChunk {
    fragments: [Option<FragmentId>; NODE_CHUNK_LEN],
    generations: [u8; NODE_CHUNK_LEN],
    kinds: u64,
    used: u64,
    overflow: u64,
    second: Option<Box<[SecondSlot; NODE_CHUNK_LEN]>>,
}

impl NodeChunk {
    fn new() -> Box<Self> {
        Box::new(Self {
            fragments: [None; NODE_CHUNK_LEN],
            generations: [0; NODE_CHUNK_LEN],
            kinds: 0,
            used: 0,
            overflow: 0,
            second: None,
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

    fn retain_second(&mut self, kind: SlotKind, keep: Keep<'_>) -> usize {
        let Some(entries) = self.second.as_deref_mut() else {
            return 0;
        };
        let mut kept = 0usize;
        for (slot, entry) in entries.iter_mut().enumerate() {
            let remove = match entry {
                Some((entry_kind, _, id)) => *entry_kind == kind && !keep(id),
                None => false,
            };
            if remove {
                *entry = None;
                self.overflow &= !(1u64 << slot);
            } else if entry.is_some() {
                kept += 1;
            }
        }
        if self.overflow == 0 {
            self.second = None;
        }
        kept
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
        if !on && chunk.overflow == 0 {
            chunk.second = None;
        }
    }
    let _ = entry.take_if(|chunk| !on && chunk.used == 0 && chunk.overflow == 0);
}

/// One fragment per node and kind, indexed by `NodeId::index()`. `overflow_node` holds
/// `NodeId::OVERFLOW`; a slot keeps its generation, so stale ids miss.
#[derive(Debug, Default)]
pub(super) struct DenseNodeFragments {
    pub(super) chunks: Vec<Option<Box<NodeChunk>>>,
    overflow_node: [Option<(u8, FragmentId)>; 2],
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
        let index = node.index();
        if index == NodeId::OVERFLOW.index() {
            let (stored, id) =
                self.overflow_node[usize::from(kind == SlotKind::Inline)].as_ref()?;
            return (*stored == node.generation()).then_some(id);
        }
        let chunk = self
            .chunks
            .get(index as usize >> NODE_CHUNK_SHIFT)?
            .as_deref()?;
        let entries = chunk.second.as_deref()?;
        let (stored_kind, stored, id) = entries[index as usize & NODE_CHUNK_MASK].as_ref()?;
        (*stored_kind == kind && *stored == node.generation()).then_some(id)
    }

    fn put_second(&mut self, index: u32, entry: SecondEntry) -> Option<(u8, FragmentId)> {
        if index == NodeId::OVERFLOW.index() {
            let slot = &mut self.overflow_node[usize::from(entry.0 == SlotKind::Inline)];
            return slot.replace((entry.1, entry.2));
        }
        let slot = index as usize & NODE_CHUNK_MASK;
        let before = {
            let chunk = self.chunks[index as usize >> NODE_CHUNK_SHIFT].as_deref_mut()?;
            let entries = chunk
                .second
                .get_or_insert_with(|| Box::new([None; NODE_CHUNK_LEN]));
            entries[slot].replace(entry)
        };
        set_overflow_bit(&mut self.chunks, index, true);
        before.map(|(_, generation, id)| (generation, id))
    }

    fn take_second(&mut self, kind: SlotKind, index: u32) -> Option<(u8, FragmentId)> {
        if index == NodeId::OVERFLOW.index() {
            return self.overflow_node[usize::from(kind == SlotKind::Inline)].take();
        }
        let slot = index as usize & NODE_CHUNK_MASK;
        let previous = {
            let chunk = self
                .chunks
                .get_mut(index as usize >> NODE_CHUNK_SHIFT)?
                .as_deref_mut()?;
            let entries = chunk.second.as_deref_mut()?;
            let (stored_kind, generation, id) = entries[slot]?;
            if stored_kind != kind {
                return None;
            }
            entries[slot] = None;
            (generation, id)
        };
        set_overflow_bit(&mut self.chunks, index, false);
        Some(previous)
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
                // Free or another generation: the second table drops this kind, keeps the other.
                let previous = if !self.has_overflow_bit(index) {
                    None
                } else {
                    self.overflow_take(kind, node)
                };
                if old.is_none() || old_kind != kind {
                    self.count += 1;
                }
                if let Some(old) = old.filter(|_| old_kind != kind) {
                    self.put_second(index as u32, (old_kind, old_generation, old));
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
        // The node has both kinds, or is `OVERFLOW`: this kind is held in the second table.
        let before = self.put_second(index as u32, (kind, generation, id));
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
        self.overflow_get(kind, node)?;
        self.overflow_take(kind, *node)
    }

    fn overflow_take(&mut self, kind: SlotKind, node: NodeId) -> Option<FragmentId> {
        #[cfg(test)]
        OVERFLOW_TAKES.with(|count| count.set(count.get() + 1));
        let (generation, id) = self.take_second(kind, node.index())?;
        self.count -= 1;
        (generation == node.generation()).then_some(id)
    }

    pub(super) fn clear(&mut self) {
        self.chunks.clear();
        self.overflow_node = [None; 2];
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
            count += chunk.retain_second(kind, &mut keep);
        }
        for (slot, slot_kind) in [SlotKind::First, SlotKind::Inline].into_iter().enumerate() {
            if let Some((generation, mut id)) = self.overflow_node[slot] {
                if slot_kind != kind || keep(&mut id) {
                    self.overflow_node[slot] = Some((generation, id));
                    count += 1;
                } else {
                    self.overflow_node[slot] = None;
                }
            }
        }
        for entry in &mut self.chunks {
            entry.take_if(|chunk| chunk.used == 0 && chunk.overflow == 0);
        }
        self.count = count;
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
        let second = self
            .chunks
            .iter()
            .enumerate()
            .filter_map(|(chunk, entry)| {
                let entries = entry.as_deref()?.second.as_deref()?;
                Some((chunk * NODE_CHUNK_LEN, entries))
            })
            .flat_map(move |(base, entries)| {
                entries.iter().enumerate().filter_map(move |(slot, entry)| {
                    let &(entry_kind, generation, id) = entry.as_ref()?;
                    if entry_kind != kind {
                        return None;
                    }
                    NodeId::from_parts((base + slot) as u32, generation).map(|node| (node, id))
                })
            });
        let overflow = self
            .overflow_node
            .iter()
            .zip([SlotKind::First, SlotKind::Inline])
            .filter_map(move |(entry, entry_kind)| {
                let &(generation, id) = entry.as_ref().filter(|_| entry_kind == kind)?;
                NodeId::from_parts(NodeId::OVERFLOW.index(), generation).map(|node| (node, id))
            });
        dense.chain(second).chain(overflow)
    }
}
