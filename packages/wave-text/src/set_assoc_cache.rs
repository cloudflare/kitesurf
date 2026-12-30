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
mod tests;
