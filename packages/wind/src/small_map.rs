// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Small maps: a linear scan until the map grows, then a shared non-generic index.

use std::{
    borrow::Borrow,
    fmt,
    hash::{Hash, Hasher},
};

use rustc_hash::FxHasher;

/// Entries up to this many are found by scanning the vector.
const SMALL_LIMIT: usize = 16;
const EMPTY_SLOT: u32 = u32::MAX;

#[derive(Clone, Copy, Debug)]
struct Bucket {
    hash: u64,
    slot: u32,
}

/// Open-addressed index of hashes and entry slots, with no generic parameters.
#[derive(Clone, Debug)]
struct Index {
    buckets: Vec<Bucket>,
}

impl Index {
    fn find(&self, hash: u64, eq: &mut dyn FnMut(u32) -> bool) -> Option<u32> {
        let mask = self.buckets.len() - 1;
        let mut pos = hash as usize & mask;
        loop {
            let bucket = self.buckets[pos];
            if bucket.slot == EMPTY_SLOT {
                return None;
            }
            if bucket.hash == hash && eq(bucket.slot) {
                return Some(bucket.slot);
            }
            pos = (pos + 1) & mask;
        }
    }

    fn place(&mut self, hash: u64, slot: u32) {
        let mask = self.buckets.len() - 1;
        let mut pos = hash as usize & mask;
        while self.buckets[pos].slot != EMPTY_SLOT {
            pos = (pos + 1) & mask;
        }
        self.buckets[pos] = Bucket { hash, slot };
    }
}

/// A map that scans a short vector and switches to an index once it grows.
#[derive(Clone)]
pub(crate) struct SmallMap<K, V> {
    entries: Vec<(K, V)>,
    index: Option<Box<Index>>,
}

impl<K, V> Default for SmallMap<K, V> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            index: None,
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
        self.index = None;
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
    type IntoIter = std::slice::Iter<'a, (K, V)>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.iter()
    }
}

impl<K, V> IntoIterator for SmallMap<K, V> {
    type Item = (K, V);
    type IntoIter = std::vec::IntoIter<(K, V)>;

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

    #[optimize(size)]
    fn rebuild_index(&mut self) {
        if self.entries.len() <= SMALL_LIMIT {
            self.index = None;
            return;
        }
        let cap = (self.entries.len() * 2).next_power_of_two().max(4);
        let mut index = Index {
            buckets: vec![
                Bucket {
                    hash: 0,
                    slot: EMPTY_SLOT
                };
                cap
            ],
        };
        for (slot, (key, _)) in self.entries.iter().enumerate() {
            index.place(Self::hash(key), slot as u32);
        }
        self.index = Some(Box::new(index));
    }

    #[optimize(size)]
    fn find_slot<Q: Hash + Eq + ?Sized>(&self, k: &Q, h: u64) -> Option<u32>
    where
        K: Borrow<Q>,
    {
        let borrow = |entry: &K| <K as Borrow<Q>>::borrow(entry) == k;
        if let Some(index) = &self.index {
            let entries = &self.entries;
            return index.find(h, &mut |slot| borrow(&entries[slot as usize].0));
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

    #[optimize(size)]
    pub(crate) fn insert(&mut self, key: K, value: V) -> Option<V> {
        let hash = Self::hash(&key);
        if let Some(slot) = self.find_slot(&key, hash) {
            return Some(std::mem::replace(&mut self.entries[slot as usize].1, value));
        }
        self.push_entry(key, value, hash);
        None
    }

    #[optimize(size)]
    fn push_entry(&mut self, key: K, value: V, hash: u64) -> usize {
        let slot = self.entries.len();
        self.entries.push((key, value));
        if self.entries.len() <= SMALL_LIMIT {
            return slot;
        }
        if let Some(index) = &mut self.index
            && index.buckets.len() >= self.entries.len() * 2
        {
            index.place(hash, slot as u32);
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

    #[optimize(size)]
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

    pub(crate) fn remove<Q: Hash + Eq + ?Sized>(&mut self, value: &Q) -> bool
    where
        T: Borrow<Q>,
    {
        self.map.remove(value).is_some()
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

    #[test]
    fn promotes_and_looks_up() {
        let mut map: SmallMap<u32, u32> = (0..=SMALL_LIMIT as u32).map(|k| (k, k * 2)).collect();
        assert!(map.index.is_some());
        assert_eq!(map.len(), SMALL_LIMIT + 1);
        assert_eq!(map.get(&3), Some(&6));
        assert_eq!(map.insert(3, 9), Some(6));
        assert_eq!(map.get_mut(&3).copied(), Some(9));
        let small: SmallMap<u32, u32> = (0..SMALL_LIMIT as u32).map(|k| (k, k)).collect();
        assert!(small.index.is_none());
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
        assert!(map.index.is_some());
        assert_eq!(map.get(&2), Some(&5));
        map.retain(|&k, _| k < 4);
        assert!(map.index.is_none());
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
