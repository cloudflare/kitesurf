// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fixed 8-way set-associative cache with Tree-PLRU replacement.

pub(crate) const WAYS: usize = 8;

/// Sets allocated together on first use of any set in the group.
const GROUP: usize = 16;
const GROUP_BITS: usize = 4;
const GROUP_MASK: usize = GROUP - 1;

/// Way occupancy masks for heap nodes: root 0, then levels down to leaves 7..=14.
const SUBTREE_MASKS: [u8; 15] = [
    0xff, 0x0f, 0xf0, 0x03, 0x0c, 0x30, 0xc0, 0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80,
];

#[derive(Debug)]
struct CacheSet<V> {
    tags: [u8; WAYS],
    keys: [u64; WAYS],
    plru: u8,
    vals: [V; WAYS],
}

impl<V: Copy + Default> CacheSet<V> {
    fn new() -> Self {
        Self {
            tags: [0; WAYS],
            keys: [0; WAYS],
            plru: 0,
            vals: [V::default(); WAYS],
        }
    }

    fn clear(&mut self) {
        self.tags = [0; WAYS];
        self.plru = 0;
    }
}

#[derive(Debug)]
pub(crate) struct SetAssocCache<V> {
    /// Set groups, allocated on first insert; an absent group is 16 empty sets.
    groups: Vec<Option<Box<[CacheSet<V>; GROUP]>>>,
    num_sets: usize,
    len: usize,
    max_entries: usize,
}

impl<V: Copy + Default> SetAssocCache<V> {
    pub(crate) fn new(max_entries: usize) -> Self {
        let num_sets = if max_entries == 0 {
            0
        } else {
            max_entries.div_ceil(WAYS).next_power_of_two()
        };
        Self {
            groups: Vec::new(),
            num_sets,
            len: 0,
            max_entries,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn clear(&mut self) {
        for group in self.groups.iter_mut().flatten() {
            for set in group.iter_mut() {
                set.clear();
            }
        }
        self.len = 0;
    }

    #[inline]
    pub(crate) fn get(&mut self, key: u64, eq: impl Fn(&V) -> bool) -> Option<V> {
        let index = self.set_index(key)?;
        let set = self.set_at_mut(index)?;
        let mut ways = match_mask(&set.tags, fingerprint(key));
        while ways != 0 {
            let way = ways.trailing_zeros() as usize;
            ways &= ways - 1;
            if set.keys[way] != key {
                continue;
            }
            let value = set.vals[way];
            if !eq(&value) {
                continue;
            }
            touch(&mut set.plru, way);
            return Some(value);
        }
        None
    }

    pub(crate) fn insert(&mut self, key: u64, value: V) {
        if self.num_sets == 0 {
            return;
        }
        if self.groups.is_empty() {
            self.groups
                .resize_with(self.num_sets.div_ceil(GROUP), || None);
        }
        let index = (key as usize) & (self.num_sets - 1);
        let fp = fingerprint(key);
        self.ensure_group(index);
        let Some(set) = self.set_at_mut(index) else {
            return;
        };
        let mut ways = match_mask(&set.tags, fp);
        while ways != 0 {
            let way = ways.trailing_zeros() as usize;
            ways &= ways - 1;
            if set.keys[way] == key {
                set.keys[way] = key;
                set.tags[way] = fp;
                set.vals[way] = value;
                touch(&mut set.plru, way);
                return;
            }
        }
        if !set.tags.contains(&0) {
            let way = victim_way(set);
            set.keys[way] = key;
            set.tags[way] = fp;
            set.vals[way] = value;
            touch(&mut set.plru, way);
            return;
        }
        if self.len >= self.max_entries {
            self.evict_one(index);
        }
        let Some(set) = self.set_at_mut(index) else {
            return;
        };
        let Some(way) = set.tags.iter().position(|&tag| tag == 0) else {
            return;
        };
        set.keys[way] = key;
        set.tags[way] = fp;
        set.vals[way] = value;
        touch(&mut set.plru, way);
        self.len = self.len.saturating_add(1);
    }

    #[inline]
    fn set_index(&self, key: u64) -> Option<usize> {
        if self.groups.is_empty() {
            return None;
        }
        Some((key as usize) & (self.num_sets - 1))
    }

    #[inline]
    fn set_at_mut(&mut self, index: usize) -> Option<&mut CacheSet<V>> {
        let group = self.groups.get_mut(index >> GROUP_BITS)?;
        group.as_deref_mut()?.get_mut(index & GROUP_MASK)
    }

    fn ensure_group(&mut self, index: usize) {
        let Some(group) = self.groups.get_mut(index >> GROUP_BITS) else {
            return;
        };
        if group.is_none() {
            *group = Some(Box::new(std::array::from_fn(|_| CacheSet::new())));
        }
    }

    #[cfg(test)]
    fn preallocate(&mut self) {
        if self.num_sets != 0 {
            self.groups.resize_with(self.num_sets.div_ceil(GROUP), || {
                Some(Box::new(std::array::from_fn(|_| CacheSet::new())))
            });
        }
    }

    fn evict_one(&mut self, start_index: usize) {
        let count = self.num_sets;
        if count == 0 {
            return;
        }
        for offset in 0..count {
            let index = (start_index + offset) & (count - 1);
            let Some(set) = self.set_at_mut(index) else {
                continue;
            };
            if set.tags.iter().all(|&tag| tag == 0) {
                continue;
            }
            let way = victim_way(set);
            set.tags[way] = 0;
            self.len = self.len.saturating_sub(1);
            return;
        }
    }
}

#[inline]
fn fingerprint(key: u64) -> u8 {
    ((key >> 56) as u8) | 1
}

fn touch(plru: &mut u8, way: usize) {
    let mut node = 0usize;
    for level in (0..3).rev() {
        let dir = (way >> level) & 1;
        if dir == 0 {
            *plru |= 1u8 << node;
        } else {
            *plru &= !(1u8 << node);
        }
        node = if dir == 0 { 2 * node + 1 } else { 2 * node + 2 };
    }
}

fn victim_way<V>(set: &CacheSet<V>) -> usize {
    let mut occupied = 0u8;
    for (way, &tag) in set.tags.iter().enumerate() {
        if tag != 0 {
            occupied |= 1u8 << way;
        }
    }
    let mut node = 0usize;
    for _ in 0..3 {
        let left = 2 * node + 1;
        let right = left + 1;
        let (first, second) = if (set.plru >> node) & 1 == 1 {
            (right, left)
        } else {
            (left, right)
        };
        let first_live = subtree_live(occupied, first);
        let second_live = subtree_live(occupied, second);
        node = if first_live || !second_live {
            first
        } else {
            second
        };
    }
    node.saturating_sub(7)
}

fn subtree_live(occupied: u8, node: usize) -> bool {
    let mask = SUBTREE_MASKS.get(node).copied().unwrap_or(0);
    occupied & mask != 0
}

/// Match all 8 tags at once with one Wasm SIMD compare.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn match_mask(tags: &[u8; WAYS], fp: u8) -> u32 {
    use core::arch::wasm32::{u64x2, u8x16_bitmask, u8x16_eq, u8x16_splat};
    let lo = u64::from_le_bytes(*tags);
    let lanes = u64x2(lo, 0);
    let eq = u8x16_eq(lanes, u8x16_splat(fp));
    u32::from(u8x16_bitmask(eq)) & 0xff
}

/// Match all 8 tags with one 64-bit SWAR zero-byte test.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline]
fn match_mask(tags: &[u8; WAYS], fp: u8) -> u32 {
    const LOW7: u64 = 0x7f7f_7f7f_7f7f_7f7f;
    let word = u64::from_le_bytes(*tags);
    let x = word ^ u64::from(fp).wrapping_mul(0x0101_0101_0101_0101);
    let t = (x & LOW7) + LOW7;
    let mut bits = !(t | x | LOW7);
    let mut mask = 0u32;
    while bits != 0 {
        let way = bits.trailing_zeros() >> 3;
        mask |= 1 << way;
        bits &= bits - 1;
    }
    mask
}

#[cfg(test)]
mod tests {
    use super::SetAssocCache;

    fn key(index: u64) -> u64 {
        ((index + 1) << 56) | (index + 1)
    }

    #[test]
    fn hits_misses_and_tag_collisions() {
        let mut cache = SetAssocCache::new(8);
        let a = 0x0100_0000_0000_0000;
        let b = 0x0100_0000_0000_0100;
        let c = 0x0100_0000_0000_0200;
        cache.insert(a, 10u32);
        cache.insert(b, 20u32);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get(a, |v| *v == 10), Some(10));
        assert_eq!(cache.get(b, |v| *v == 20), Some(20));
        assert_eq!(cache.get(c, |_| true), None);
        assert_eq!(cache.get(a, |_| false), None);
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn enforces_entry_cap_and_zero_cap() {
        let mut cache = SetAssocCache::new(2);
        cache.insert(key(0), 0u32);
        cache.insert(key(1), 1u32);
        cache.insert(key(2), 2u32);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get(key(0), |_| true), None);
        assert!(cache.get(key(2), |_| true).is_some());
        let mut zero = SetAssocCache::<u32>::new(0);
        zero.insert(key(0), 1);
        assert_eq!(zero.len(), 0);
        assert_eq!(zero.get(key(0), |_| true), None);
    }

    #[test]
    fn tree_plru_evicts_in_order_and_honours_hits() {
        let mut cache = SetAssocCache::new(8);
        for i in 0..8 {
            cache.insert(key(i), i as u32);
        }
        cache.insert(key(8), 8);
        assert_eq!(cache.get(key(0), |_| true), None);
        assert!(cache.get(key(8), |_| true).is_some());
        cache.insert(key(9), 9);
        assert_eq!(cache.get(key(4), |_| true), None);
        cache.insert(key(10), 10);
        assert_eq!(cache.get(key(2), |_| true), None);
        let mut cache = SetAssocCache::new(8);
        for i in 0..8 {
            cache.insert(key(i), i as u32);
        }
        assert!(cache.get(key(0), |_| true).is_some());
        cache.insert(key(8), 8);
        assert!(cache.get(key(0), |_| true).is_some());
        assert_eq!(cache.get(key(4), |_| true), None);
    }

    #[test]
    fn lazy_groups_match_eager_allocation() {
        let mut lazy = SetAssocCache::new(64);
        let mut eager = SetAssocCache::new(64);
        eager.preallocate();
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut keys = Vec::new();
        for step in 0..2000 {
            let key = next() | 1;
            if step % 3 == 0 {
                keys.push(key);
                lazy.insert(key, key as u32);
                eager.insert(key, key as u32);
            } else {
                let probe = if keys.is_empty() {
                    key
                } else {
                    keys[next() as usize % keys.len()]
                };
                assert_eq!(lazy.get(probe, |_| true), eager.get(probe, |_| true));
            }
            assert_eq!(lazy.len(), eager.len());
        }
    }

    #[test]
    fn clear_resets_tags_and_plru() {
        let mut cache = SetAssocCache::new(8);
        for i in 0..8 {
            cache.insert(key(i), i as u32);
        }
        cache.clear();
        assert_eq!(cache.len(), 0);
        for i in 0..8 {
            assert_eq!(cache.get(key(i), |_| true), None);
        }
        cache.insert(key(0), 7);
        assert_eq!(cache.get(key(0), |v| *v == 7), Some(7));
        assert_eq!(cache.len(), 1);
    }
}
