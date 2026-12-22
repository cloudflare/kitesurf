// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A set of small numbers. The collector keeps one bit for every slot and every granule, which
//! is under one percent of the heap.

#[derive(Clone, Debug, Default)]
pub(crate) struct BitSet {
    words: Vec<u64>,
}

impl BitSet {
    pub(crate) fn with_len(len: usize) -> Self {
        let mut set = Self::default();
        set.resize(len);
        set
    }

    pub(crate) fn resize(&mut self, len: usize) {
        self.words.resize(len.div_ceil(64), 0);
    }

    pub(crate) fn clear(&mut self) {
        self.words.fill(0);
    }

    /// Whatever is beyond the end is not in the set. New slots rely on that, because the set
    /// only grows when a collection starts.
    #[inline(always)]
    pub(crate) fn word(&self, at: usize) -> u64 {
        self.words.get(at).copied().unwrap_or(0)
    }

    #[inline(always)]
    pub(crate) fn contains(&self, index: u32) -> bool {
        (self.word((index >> 6) as usize) >> (index & 63)) & 1 != 0
    }

    /// Returns whether `index` is new. Something beyond the end cannot be added, and is never
    /// reported as new, so that a cycle of such values could not keep the collector busy.
    #[inline(always)]
    pub(crate) fn insert(&mut self, index: u32) -> bool {
        let Some(word) = self.words.get_mut((index >> 6) as usize) else {
            return false;
        };
        let bit = 1 << (index & 63);
        let is_new = *word & bit == 0;
        *word |= bit;
        is_new
    }

    #[inline(always)]
    pub(crate) fn remove(&mut self, index: u32) {
        if let Some(word) = self.words.get_mut((index >> 6) as usize) {
            *word &= !(1 << (index & 63));
        }
    }

    pub(crate) fn count(&self) -> usize {
        self.words
            .iter()
            .map(|word| word.count_ones() as usize)
            .sum()
    }
}

/// A free list that is filled from the highest number down hands out the lowest first, so that new
/// values lie together.
pub(crate) fn take_highest(word: &mut u64) -> Option<u32> {
    let bit = word.checked_ilog2()?;
    *word ^= 1 << bit;
    Some(bit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_set_remembers_members_and_ignores_what_is_beyond_its_end() {
        let mut set = BitSet::with_len(70);
        assert!(set.insert(0) && set.insert(69));
        assert!(!set.insert(69));
        assert!(!set.insert(200) && !set.contains(200));
        set.remove(0);
        set.remove(200);
        assert!(!set.contains(0) && set.contains(69));
        assert_eq!(set.count(), 1);
        set.resize(300);
        assert!(set.contains(69) && set.insert(200));
        set.clear();
        assert!(!set.contains(69) && !set.contains(200));
    }
}
