// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Small maps: a linear scan until the map grows, then a shared non-generic index.

use core::fmt;
use core::borrow::Borrow;
use core::hash::{Hash, Hasher};
use alloc::vec;
use alloc::boxed::Box;
use alloc::vec::Vec;

use rustc_hash::FxHasher;

/// Entries up to this many are found by scanning the vector.
const SMALL_LIMIT: usize = 16;
const DICT_HASH_MUL: u32 = 0x9E37_79B1;
pub(crate) const TOMB_U32: u32 = 0x0000_FFFF;
pub(crate) const TOMBSTONE_SLOT: u64 = 1u64 << 32;
/// Largest entry position a compact slot can hold.
pub(crate) const COMPACT_POS_MAX: usize = 0xFFFE;

#[inline(always)]
fn hash_slot(hash: u32, len: usize) -> usize {
    (hash.wrapping_mul(DICT_HASH_MUL) >> (32 - len.trailing_zeros())) as usize
}

fn target_cap(needed: usize) -> usize {
    ((needed.saturating_mul(4).saturating_add(2)) / 3)
        .next_power_of_two()
        .max(16)
}

/// Open-addressed index of entry positions, with no generic parameters.
#[derive(Clone, Debug, Default)]
pub(crate) enum CompactIndex {
    #[default]
    Empty,
    Compact(Box<[u32]>),
    Wide(Box<[u64]>),
}

trait Slot: Copy + PartialEq {
    const EMPTY: Self;
    const TOMB: Self;
    fn tag(hash: u32) -> u32;
    fn encode(tag: u32, pos: usize) -> Self;
    fn decode(slot: Self, tag: u32) -> Option<usize>;
}

impl Slot for u32 {
    const EMPTY: Self = 0;
    const TOMB: Self = TOMB_U32;

    #[inline(always)]
    fn tag(hash: u32) -> u32 {
        hash << 16
    }

    #[inline(always)]
    fn encode(tag: u32, pos: usize) -> Self {
        tag | (pos as u32 + 1)
    }

    #[inline(always)]
    fn decode(slot: Self, tag: u32) -> Option<usize> {
        let diff = slot ^ tag;
        let pos = diff.wrapping_sub(1);
        (pos < 0xFFFE).then_some(pos as usize)
    }
}

impl Slot for u64 {
    const EMPTY: Self = 0;
    const TOMB: Self = TOMBSTONE_SLOT;

    #[inline(always)]
    fn tag(hash: u32) -> u32 {
        hash.wrapping_add(1).max(1)
    }

    #[inline(always)]
    fn encode(tag: u32, pos: usize) -> Self {
        u64::from(tag) | (u64::from(pos as u32) << 32)
    }

    #[inline(always)]
    fn decode(slot: Self, tag: u32) -> Option<usize> {
        (slot as u32 == tag).then_some((slot >> 32) as usize)
    }
}

impl CompactIndex {
    pub(crate) fn with_capacity(needed: usize, entries_len: usize) -> Self {
        let cap = target_cap(needed);
        if entries_len >= COMPACT_POS_MAX || needed >= COMPACT_POS_MAX {
            Self::Wide(vec![u64::EMPTY; cap].into_boxed_slice())
        } else {
            Self::Compact(vec![u32::EMPTY; cap].into_boxed_slice())
        }
    }

    /// Allocates a pre-sized open-addressed index fallibly for `needed` entries.
    /// Returns `Err(())` when the capacity calculation overflows or allocation fails.
    pub(crate) fn try_with_capacity(needed: usize, entries_len: usize) -> Result<Self, ()> {
        let cap = needed
            .checked_mul(4)
            .and_then(|n| n.checked_add(2))
            .map(|n| (n / 3).max(16))
            .and_then(usize::checked_next_power_of_two)
            .ok_or(())?;
        if entries_len >= COMPACT_POS_MAX || needed >= COMPACT_POS_MAX {
            let mut slots = Vec::new();
            slots.try_reserve_exact(cap).map_err(|_| ())?;
            slots.resize(cap, u64::EMPTY);
            Ok(Self::Wide(slots.into_boxed_slice()))
        } else {
            let mut slots = Vec::new();
            slots.try_reserve_exact(cap).map_err(|_| ())?;
            slots.resize(cap, u32::EMPTY);
            Ok(Self::Compact(slots.into_boxed_slice()))
        }
    }

    pub(crate) fn bytes_for_capacity(needed: usize) -> usize {
        let width = if needed >= COMPACT_POS_MAX { 8 } else { 4 };
        target_cap(needed).saturating_mul(width)
    }

    #[inline(always)]
    pub(crate) fn needs_grow(&self, used: u32, end: usize) -> bool {
        let full = |cap: usize| (used as usize + 1) * 4 > cap * 3;
        match self {
            Self::Empty => false,
            Self::Compact(slots) => full(slots.len()) || end >= COMPACT_POS_MAX,
            Self::Wide(slots) => full(slots.len()),
        }
    }

    #[inline(always)]
    pub(crate) fn find(
        &self,
        hash: u32,
        mut eq: impl FnMut(usize) -> bool,
    ) -> Option<(usize, usize)> {
        match self {
            Self::Empty => None,
            Self::Compact(slots) => find_slots_compact(slots, hash, &mut eq),
            Self::Wide(slots) => find_slots_wide(slots, hash, &mut eq),
        }
    }

    #[inline(always)]
    pub(crate) fn claim(
        &mut self,
        hash: u32,
        pos: usize,
        mut eq: impl FnMut(usize) -> bool,
    ) -> (usize, bool) {
        match self {
            Self::Empty => (pos, false),
            Self::Compact(slots) => claim_slots_compact(slots, hash, pos, &mut eq),
            Self::Wide(slots) => claim_slots_wide(slots, hash, pos, &mut eq),
        }
    }

    pub(crate) fn rebuild(
        &mut self,
        needed: usize,
        entries_len: usize,
        items: impl Iterator<Item = (u32, usize)>,
    ) -> u32 {
        let mut index = Self::with_capacity(needed, entries_len);
        let mut used = 0u32;
        for (hash, pos) in items {
            used += u32::from(index.claim(hash, pos, |_| false).1);
        }
        *self = index;
        used
    }
}

#[inline(always)]
fn find_slots_compact(
    slots: &[u32],
    hash: u32,
    eq: &mut impl FnMut(usize) -> bool,
) -> Option<(usize, usize)> {
    find_slots(slots, hash, eq)
}

#[cold]
#[inline(never)]
fn find_slots_wide(
    slots: &[u64],
    hash: u32,
    eq: &mut impl FnMut(usize) -> bool,
) -> Option<(usize, usize)> {
    find_slots(slots, hash, eq)
}

#[inline(always)]
fn claim_slots_compact(
    slots: &mut [u32],
    hash: u32,
    pos: usize,
    eq: &mut impl FnMut(usize) -> bool,
) -> (usize, bool) {
    claim_slots(slots, hash, pos, eq)
}

#[cold]
#[inline(never)]
fn claim_slots_wide(
    slots: &mut [u64],
    hash: u32,
    pos: usize,
    eq: &mut impl FnMut(usize) -> bool,
) -> (usize, bool) {
    claim_slots(slots, hash, pos, eq)
}

#[inline(always)]
fn find_slots<S: Slot>(
    slots: &[S],
    hash: u32,
    eq: &mut impl FnMut(usize) -> bool,
) -> Option<(usize, usize)> {
    let tag = S::tag(hash);
    let mask = slots.len() - 1;
    let mut i = hash_slot(hash, slots.len());
    loop {
        let slot = *slots.get(i)?;
        if slot == S::EMPTY {
            return None;
        }
        if let Some(pos) = S::decode(slot, tag)
            && eq(pos)
        {
            return Some((i, pos));
        }
        i = (i + 1) & mask;
    }
}

#[inline(always)]
fn claim_slots<S: Slot>(
    slots: &mut [S],
    hash: u32,
    pos: usize,
    eq: &mut impl FnMut(usize) -> bool,
) -> (usize, bool) {
    let tag = S::tag(hash);
    let mask = slots.len() - 1;
    let mut i = hash_slot(hash, slots.len());
    let mut first_tomb = None;
    loop {
        let slot = slots[i];
        if slot == S::EMPTY {
            let target = first_tomb.unwrap_or(i);
            slots[target] = S::encode(tag, pos);
            return (pos, first_tomb.is_none());
        }
        if slot == S::TOMB {
            first_tomb.get_or_insert(i);
        } else if let Some(found) = S::decode(slot, tag)
            && eq(found)
        {
            return (found, false);
        }
        i = (i + 1) & mask;
    }
}

/// A map that scans a short vector and switches to an index once it grows.
#[derive(Clone)]
pub(crate) struct SmallMap<K, V> {
    entries: Vec<(K, V)>,
    index: CompactIndex,
}

impl<K, V> Default for SmallMap<K, V> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            index: CompactIndex::Empty,
        }
    }
}

impl<K: fmt::Debug, V: fmt::Debug> fmt::Debug for SmallMap<K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

impl<K, V> SmallMap<K, V> {
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub(crate) fn capacity(&self) -> usize {
        self.entries.capacity()
    }
    #[cfg(test)]
    pub(crate) fn reserve(&mut self, additional: usize) {
        self.entries.reserve(additional);
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.index = CompactIndex::Empty;
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.entries.iter().map(|(key, value)| (key, value))
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = &K> {
        self.entries.iter().map(|(key, _)| key)
    }

    pub(crate) fn values(&self) -> impl Iterator<Item = &V> {
        self.entries.iter().map(|(_, value)| value)
    }
}

impl<'a, K, V> IntoIterator for &'a SmallMap<K, V> {
    type Item = &'a (K, V);
    type IntoIter = core::slice::Iter<'a, (K, V)>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.iter()
    }
}

impl<K, V> IntoIterator for SmallMap<K, V> {
    type Item = (K, V);
    type IntoIter = alloc::vec::IntoIter<(K, V)>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

impl<K: Eq + Hash, V> SmallMap<K, V> {
    fn hash<Q: Hash + ?Sized>(key: &Q) -> u64 {
        let mut hasher = FxHasher::default();
        key.hash(&mut hasher);
        hasher.finish()
    }

    fn rebuild_index(&mut self) {
        if self.entries.len() <= SMALL_LIMIT {
            self.index = CompactIndex::Empty;
            return;
        }
        let Self { entries, index, .. } = self;
        let items = entries
            .iter()
            .enumerate()
            .map(|(pos, (key, _))| (Self::hash(key) as u32, pos));
        index.rebuild(entries.len(), entries.len(), items);
    }

    fn find_slot<Q: Hash + Eq + ?Sized>(&self, k: &Q, h: u64) -> Option<u32>
    where
        K: Borrow<Q>,
    {
        let borrow = |entry: &K| <K as Borrow<Q>>::borrow(entry) == k;
        if !matches!(self.index, CompactIndex::Empty) {
            let entries = &self.entries;
            let found = self.index.find(h as u32, |pos| {
                entries.get(pos).is_some_and(|(entry, _)| borrow(entry))
            })?;
            return Some(found.1 as u32);
        }
        let slot = self.entries.iter().position(|(entry, _)| borrow(entry))?;
        Some(slot as u32)
    }

    pub(crate) fn get<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        let slot = self.find_slot(key, Self::hash(key))?;
        Some(&self.entries[slot as usize].1)
    }

    pub(crate) fn get_mut<Q: Hash + Eq + ?Sized>(&mut self, k: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
    {
        let slot = self.find_slot(k, Self::hash(k))?;
        Some(&mut self.entries[slot as usize].1)
    }

    pub(crate) fn contains_key<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.find_slot(key, Self::hash(key)).is_some()
    }

    pub(crate) fn insert(&mut self, key: K, value: V) -> Option<V> {
        let hash = Self::hash(&key);
        if let Some(slot) = self.find_slot(&key, hash) {
            return Some(core::mem::replace(
                &mut self.entries[slot as usize].1,
                value,
            ));
        }
        self.push_entry(key, value, hash);
        None
    }

    fn push_entry(&mut self, key: K, value: V, hash: u64) -> usize {
        let slot = self.entries.len();
        if slot == self.entries.capacity() {
            assert!(
                slot < u32::MAX as usize,
                "SmallMap exceeded 32-bit index space"
            );
        }
        self.entries.push((key, value));
        if self.entries.len() <= SMALL_LIMIT {
            return slot;
        }
        if !matches!(self.index, CompactIndex::Empty) && !self.index.needs_grow(slot as u32, slot) {
            let _ = self.index.claim(hash as u32, slot, |_| false);
            return slot;
        }
        self.rebuild_index();
        slot
    }

    pub(crate) fn remove<Q: Hash + Eq + ?Sized>(&mut self, k: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        let slot = self.find_slot(k, Self::hash(k))? as usize;
        let (_, value) = self.entries.remove(slot);
        self.rebuild_index();
        Some(value)
    }

    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&K, &mut V) -> bool) {
        self.entries.retain_mut(|(key, value)| keep(key, value));
        self.rebuild_index();
    }

    pub(crate) fn trim(&mut self) {
        crate::heap::trim_list(&mut self.entries);
        self.rebuild_index();
    }

    pub(crate) fn entry(&mut self, key: K) -> Entry<'_, K, V> {
        let hash = Self::hash(&key);
        let found = self.find_slot(&key, hash);
        match found {
            Some(slot) => Entry::Occupied { map: self, slot },
            None => Entry::Vacant {
                map: self,
                key,
                hash,
            },
        }
    }
}

impl<K: Eq + Hash, V> FromIterator<(K, V)> for SmallMap<K, V> {
    fn from_iter<T: IntoIterator<Item = (K, V)>>(iter: T) -> Self {
        let mut map = Self::default();
        for (key, value) in iter {
            map.insert(key, value);
        }
        map
    }
}

pub(crate) enum Entry<'a, K, V> {
    Occupied {
        map: &'a mut SmallMap<K, V>,
        slot: u32,
    },
    Vacant {
        map: &'a mut SmallMap<K, V>,
        key: K,
        hash: u64,
    },
}

impl<'a, K: Eq + Hash, V> Entry<'a, K, V> {
    pub(crate) fn or_insert(self, default: V) -> &'a mut V {
        match self {
            Entry::Occupied { map, slot } => &mut map.entries[slot as usize].1,
            Entry::Vacant { map, key, hash } => {
                let slot = map.push_entry(key, default, hash);
                &mut map.entries[slot].1
            }
        }
    }

    pub(crate) fn or_default(self) -> &'a mut V
    where
        V: Default,
    {
        self.or_insert(V::default())
    }
}

/// A set that scans a short vector and switches to a shared index once it grows.
#[derive(Clone, Debug)]
pub(crate) struct SmallSet<T> {
    map: SmallMap<T, ()>,
}

impl<T> Default for SmallSet<T> {
    fn default() -> Self {
        Self {
            map: SmallMap::default(),
        }
    }
}

impl<T: Eq + Hash> SmallSet<T> {
    pub(crate) fn insert(&mut self, value: T) -> bool {
        self.map.insert(value, ()).is_none()
    }

    pub(crate) fn contains<Q: Hash + Eq + ?Sized>(&self, value: &Q) -> bool
    where
        T: Borrow<Q>,
    {
        self.map.contains_key(value)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

impl<T: Eq + Hash> FromIterator<T> for SmallSet<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let mut set = Self::default();
        for value in iter {
            set.insert(value);
        }
        set
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;
    use alloc::string::String;

    #[test]
    fn promotes_and_looks_up() {
        let mut map: SmallMap<u32, u32> = (0..=SMALL_LIMIT as u32).map(|k| (k, k * 2)).collect();
        assert!(!matches!(map.index, CompactIndex::Empty));
        assert_eq!(map.len(), SMALL_LIMIT + 1);
        assert_eq!(map.get(&3), Some(&6));
        assert_eq!(map.insert(3, 9), Some(6));
        assert_eq!(map.get_mut(&3).copied(), Some(9));
        let small: SmallMap<u32, u32> = (0..SMALL_LIMIT as u32).map(|k| (k, k)).collect();
        assert!(matches!(small.index, CompactIndex::Empty));
    }

    #[test]
    fn borrows_str_keys_entries_and_clone() {
        let mut map: SmallMap<String, u32> = SmallMap::default();
        for i in 0..(SMALL_LIMIT as u32 + 4) {
            map.insert(format!("k{i}"), i);
        }
        *map.entry(String::from("k1")).or_default() += 10;
        assert_eq!(map.get("k1"), Some(&11));
        assert!(map.contains_key("k19"));
        assert!(!map.contains_key("k20"));
        let mut copy = map.clone();
        assert_eq!(copy.remove("k3"), Some(3));
        assert_eq!(map.get("k3"), Some(&3));
        assert_eq!(copy.get("k3"), None);
        assert_eq!(*map.entry(String::from("new")).or_insert(5), 5);
        assert_eq!(map.get("absent"), None);
    }

    #[test]
    fn retain_clear_and_iterate() {
        let mut map: SmallMap<u32, u32> = (0..40).map(|k| (k, k * 2)).collect();
        map.retain(|&k, v| {
            *v += 1;
            k % 2 == 0
        });
        assert!(!matches!(map.index, CompactIndex::Empty));
        assert_eq!(map.get(&2), Some(&5));
        map.retain(|&k, _| k < 4);
        assert!(matches!(map.index, CompactIndex::Empty));
        assert_eq!(map.remove(&2), Some(5));
        assert_eq!(map.remove(&2), None);
        assert_eq!(map.values().sum::<u32>(), 1);
        assert_eq!(map.keys().count(), 1);
        assert_eq!(map.iter().count(), 1);
        assert_eq!((&map).into_iter().count(), 1);
        assert!(map.capacity() >= 2);
        map.reserve(4);
        map.clear();
        assert!(map.is_empty());
        assert_eq!(
            format!("{:?}", SmallMap::<u32, u32>::from_iter([(1, 2)])),
            "{1: 2}"
        );
    }
}
