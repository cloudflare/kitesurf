// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sharing of identical cold fragment records between fragments.

use std::hash::Hasher;

use rustc_hash::FxHasher;

use super::{FragmentRare, FragmentTree, FLAG_OWNS_RARE, NO_RARE};
use crate::FragmentId;

/// The latest record of cold data for one hash of it. Its owner may still change it, until another
/// fragment shares it. A stale entry is harmless, as a match is confirmed by comparing records.
#[derive(Clone, Copy, Debug)]
pub(super) struct RareEntry {
    pub(super) slot: u32,
    owner: Option<FragmentId>,
}

/// Hash of a record's content, with `-0.0` hashing as `0.0` like `PartialEq` treats it.
pub(super) fn rare_hash(rare: &FragmentRare) -> u64 {
    let pair = |a: f32, b: f32| {
        let a = if a == 0.0 { 0 } else { a.to_bits() };
        let b = if b == 0.0 { 0 } else { b.to_bits() };
        (u64::from(a) << 32) | u64::from(b)
    };
    let words = [
        pair(rare.padding.top, rare.padding.right),
        pair(rare.padding.bottom, rare.padding.left),
        pair(rare.border.top, rare.border.right),
        pair(rare.border.bottom, rare.border.left),
        pair(rare.margin.top, rare.margin.right),
        pair(rare.margin.bottom, rare.margin.left),
        pair(rare.ink_overflow.x, rare.ink_overflow.y),
        pair(rare.ink_overflow.width, rare.ink_overflow.height),
        pair(rare.scroll_overflow.width, rare.scroll_overflow.height),
    ];
    let mut hash = FxHasher::default();
    for word in words {
        hash.write_u64(word);
    }
    let z_index = match rare.z_index {
        Some(z_index) => (u64::from(z_index as u32) << 1) | 1,
        None => 0,
    };
    hash.write_u64(z_index);
    hash.finish()
}

impl FragmentTree {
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
