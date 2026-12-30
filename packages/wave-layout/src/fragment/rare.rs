// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sharing of identical cold fragment records between fragments.

use std::hash::Hasher;

use rustc_hash::FxHasher;

use super::{FragmentRare, FragmentTree, RareEdges, FLAG_OWNS_RARE, NO_EDGES, NO_RARE};
use crate::FragmentId;

/// The latest record of cold data for one hash of it. Its owner may still change it, until another
/// fragment shares it. A stale entry is harmless, as a match is confirmed by comparing records.
#[derive(Clone, Copy, Debug)]
pub(super) struct RareEntry {
    pub(super) slot: u32,
    owner: Option<FragmentId>,
}

fn pair(a: f32, b: f32) -> u64 {
    let a = if a == 0.0 { 0 } else { a.to_bits() };
    let b = if b == 0.0 { 0 } else { b.to_bits() };
    (u64::from(a) << 32) | u64::from(b)
}

fn edges_hash(edges: &RareEdges) -> u64 {
    let words = [
        pair(edges.padding.top, edges.padding.right),
        pair(edges.padding.bottom, edges.padding.left),
        pair(edges.border.top, edges.border.right),
        pair(edges.border.bottom, edges.border.left),
        pair(edges.margin.top, edges.margin.right),
        pair(edges.margin.bottom, edges.margin.left),
    ];
    let mut hash = FxHasher::default();
    for word in words {
        hash.write_u64(word);
    }
    hash.finish()
}

/// Hash of a record's content, with `-0.0` hashing as `0.0` like `PartialEq` treats it.
pub(super) fn rare_hash(rare: &FragmentRare) -> u64 {
    let mut hash = FxHasher::default();
    hash.write_u32(rare.edges);
    hash.write_u64(pair(rare.ink_overflow.x, rare.ink_overflow.y));
    hash.write_u64(pair(rare.ink_overflow.width, rare.ink_overflow.height));
    hash.write_u64(pair(
        rare.scroll_overflow.width,
        rare.scroll_overflow.height,
    ));
    let z_index = match rare.z_index {
        Some(z_index) => (u64::from(z_index as u32) << 1) | 1,
        None => 0,
    };
    hash.write_u64(z_index);
    hash.finish()
}

impl FragmentTree {
    /// The edge set named by `id`, or the default when it names none.
    pub(super) fn edge_set(&self, id: u32) -> RareEdges {
        if id == NO_EDGES {
            return RareEdges::default();
        }
        self.edges.get(id as usize).copied().unwrap_or_default()
    }

    /// Share an edge set with every fragment of the tree that has the same one.
    pub(super) fn intern_edges(&mut self, edges: RareEdges) -> u32 {
        if edges == RareEdges::default() {
            return NO_EDGES;
        }
        let hash = edges_hash(&edges);
        if let Some(&id) = self.edge_index.get(&hash) {
            if self.edges.get(id as usize) == Some(&edges) {
                return id;
            }
        }
        let Ok(id) = u32::try_from(self.edges.len()) else {
            return NO_EDGES;
        };
        if id == NO_EDGES {
            return NO_EDGES;
        }
        self.edges.push(edges);
        self.edge_index.insert(hash, id);
        id
    }

    /// Drop edge records added since `len`, with the index entries that name them.
    pub(super) fn rollback_edges(&mut self, len: usize) {
        let len = len.min(self.edges.len());
        // A surviving record may name an edge set that the trial made, so keep that set.
        let mut kept = Vec::new();
        for (index, record) in self.rare.iter().enumerate() {
            let id = record.edges;
            if id != NO_EDGES && id as usize >= len {
                kept.push((
                    index,
                    self.edges.get(id as usize).copied().unwrap_or_default(),
                ));
            }
        }
        for edge in self.edges.drain(len..) {
            let hash = edges_hash(&edge);
            if self
                .edge_index
                .get(&hash)
                .is_some_and(|&id| id as usize >= len)
            {
                self.edge_index.remove(&hash);
            }
        }
        for (index, set) in kept {
            let id = self.intern_edges(set);
            if let Some(record) = self.rare.get_mut(index) {
                record.edges = id;
            }
        }
        if self.edge_copy.is_some_and(|(_, to)| to as usize >= len) {
            self.edge_copy = None;
        }
    }

    /// Drop the edge records that no surviving rare record names.
    pub(super) fn compact_edges(&mut self) {
        let old_len = self.edges.len();
        let mut remap = vec![u32::MAX; old_len];
        for record in &self.rare {
            let slot = record.edges as usize;
            if record.edges != NO_EDGES && slot < old_len {
                remap[slot] = 0;
            }
        }
        let mut write = 0u32;
        for old in 0..old_len {
            if remap[old] == u32::MAX {
                continue;
            }
            let record = self.edges[old];
            self.edges[write as usize] = record;
            remap[old] = write;
            write += 1;
        }
        self.edges.truncate(write as usize);
        for record in &mut self.rare {
            if record.edges == NO_EDGES {
                continue;
            }
            let slot = remap
                .get(record.edges as usize)
                .copied()
                .unwrap_or(u32::MAX);
            record.edges = if slot == u32::MAX { NO_EDGES } else { slot };
        }
        self.edge_index.clear();
        for (id, edges) in self.edges.iter().enumerate() {
            self.edge_index.insert(edges_hash(edges), id as u32);
        }
        self.edge_copy = None;
    }

    /// Copy a rare record from `src`, sharing the edge set that the source names.
    pub(super) fn put_copied_rare(
        &mut self,
        src: &FragmentTree,
        id: FragmentId,
        mut rare: FragmentRare,
    ) {
        let old = rare.edges;
        if old != NO_EDGES {
            let set = src.edge_set(old);
            let new = match self.edge_copy {
                Some((from, to)) if from == old && self.edges.get(to as usize) == Some(&set) => to,
                _ => self.intern_edges(set),
            };
            self.edge_copy = Some((old, new));
            rare.edges = new;
        }
        self.put_rare(id, rare);
    }
    /// Give a new fragment its cold data. Boxes of one style mostly have the same, and then they
    /// share the record, which nothing may change from there on.
    pub(super) fn put_rare(&mut self, id: FragmentId, rare: FragmentRare) {
        if let Some((slot, owner)) = self.rare_changed.take() {
            self.index_rare(slot, owner);
        }
        let cached = self
            .rare_last
            .and_then(|hash| self.rare_index.get(&hash).map(|entry| (hash, *entry)));
        let (hash, entry) = match cached {
            Some((hash, entry)) if self.rare.get(entry.slot as usize) == Some(&rare) => {
                (hash, entry)
            }
            _ => {
                let hash = rare_hash(&rare);
                let Some(entry) = self.rare_index.get(&hash).copied() else {
                    self.push_rare(id, rare, hash);
                    return;
                };
                if self.rare.get(entry.slot as usize) != Some(&rare) {
                    self.push_rare(id, rare, hash);
                    return;
                }
                (hash, entry)
            }
        };
        if let Some(owner) = entry.owner.and_then(|owner| self.get_mut(owner)) {
            owner.set_flag(FLAG_OWNS_RARE, false);
        }
        if let Some(stored) = self.rare_index.get_mut(&hash) {
            stored.owner = None;
        }
        if let Some(fragment) = self.get_mut(id) {
            fragment.rare_idx = entry.slot;
        }
        self.rare_last = Some(hash);
    }
    /// Index a slot whose owner may have changed it. Old entries stay, as a match compares records.
    fn index_rare(&mut self, slot: u32, id: FragmentId) {
        let Some(rare) = self.rare.get(slot as usize).copied() else {
            return;
        };
        let Some(fragment) = self.get(id) else {
            return;
        };
        if fragment.flags & FLAG_OWNS_RARE == 0 || fragment.rare_idx != slot {
            return;
        }
        let hash = rare_hash(&rare);
        self.rare_index.insert(
            hash,
            RareEntry {
                slot,
                owner: Some(id),
            },
        );
        self.rare_last = Some(hash);
    }
    fn push_rare(&mut self, id: FragmentId, rare: FragmentRare, hash: u64) {
        let Ok(slot) = u32::try_from(self.rare.len()) else {
            return;
        };
        if slot == NO_RARE {
            return;
        }
        self.rare.push(rare);
        let owner = Some(id);
        self.rare_index.insert(hash, RareEntry { slot, owner });
        self.rare_last = Some(hash);
        if let Some(fragment) = self.get_mut(id) {
            fragment.rare_idx = slot;
            fragment.set_flag(FLAG_OWNS_RARE, true);
        }
    }
    /// The cold data of a fragment to write to. A record that others have too stays as it is, and
    /// the fragment gets one of its own.
    pub(super) fn own_rare(&mut self, id: FragmentId) -> Option<&mut FragmentRare> {
        let fragment = self.get(id)?;
        if fragment.flags & FLAG_OWNS_RARE == 0 {
            let rare = fragment.rare(self).copied().unwrap_or_default();
            let hash = rare_hash(&rare);
            self.push_rare(id, rare, hash);
        }
        let slot = self.get(id)?.rare_idx;
        if let Some((old_slot, old_id)) = self.rare_changed.take() {
            if old_slot != slot {
                self.index_rare(old_slot, old_id);
            }
        }
        self.rare_changed = Some((slot, id));
        self.rare.get_mut(slot as usize)
    }
}
