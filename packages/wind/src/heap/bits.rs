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

    /// Returns `(ptr, old_bytes, new_bytes)` when `resize(len)` will grow `words` to >= 256 KiB,
    /// letting `Heap` make room below the cell table before a collection grows the mark bitmap.
    pub(crate) fn next_growth(&self, len: usize) -> Option<(usize, usize, usize)> {
        let want = len.div_ceil(64);
        let cap = self.words.capacity();
        if want <= cap {
            return None;
        }
        let new_cap = want.max(cap.saturating_mul(2));
        let new_bytes = new_cap.saturating_mul(size_of::<u64>());
        let old_bytes = cap.saturating_mul(size_of::<u64>());
        (new_bytes >= 256 * 1024).then_some((self.words.as_ptr() as usize, old_bytes, new_bytes))
    }

    /// The memory behind `len` goes back to the allocator.
    /// Nothing in the set may be that high.
    pub(crate) fn truncate(&mut self, len: usize) {
        self.words.truncate(len.div_ceil(64));
        self.words.shrink_to_fit();
    }

    pub(crate) fn last(&self) -> Option<u32> {
        let at = self.words.iter().rposition(|&word| word != 0)?;
        Some(at as u32 * 64 + self.word(at).ilog2())
    }

    #[cfg(test)]
    pub(crate) fn capacity_bytes(&self) -> usize {
        self.words.capacity() * size_of::<u64>()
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
    pub(crate) fn word_mut(&mut self, index: u32) -> Option<&mut u64> {
        self.words.get_mut((index >> 6) as usize)
    }

    #[inline(always)]
    pub(crate) fn words(&self) -> &[u64] {
        &self.words
    }

    #[inline(always)]
    pub(crate) fn words_mut(&mut self) -> &mut [u64] {
        &mut self.words
    }

    pub(crate) fn count(&self) -> usize {
        self.words
            .iter()
            .map(|word| word.count_ones() as usize)
            .sum()
    }
    #[inline(always)]
    pub(crate) fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    #[inline]
    pub(crate) fn set_bit(&mut self, index: u32) {
        let word = (index >> 6) as usize;
        if word >= self.words.len() {
            self.grow_for_word(word);
        }
        self.words[word] |= 1u64 << (index & 63);
    }

    #[cold]
    #[inline(never)]
    fn grow_for_word(&mut self, word: usize) {
        self.words.resize(word + 1, 0);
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

    /// Visits the numbers below `len` that are missing, from the highest down. A free list
    /// that is filled in this order hands out the lowest first, so new values lie together.
    pub(crate) fn each_absent(&self, len: usize, mut visit: impl FnMut(u32)) {
        for at in (0..len.div_ceil(64)).rev() {
            let mut absent = !self.word(at);
            let rest = len - at * 64;
            if rest < 64 {
                absent &= (1 << rest) - 1;
            }
            while let Some(bit) = take_highest(&mut absent) {
                visit(at as u32 * 64 + bit);
            }
        }
    }
}

/// Mark words with a summary bit per word, so clears and sweeps skip empty 64-word blocks.
#[derive(Clone, Debug, Default)]
pub(crate) struct MarkBits {
    bits: BitSet,
    summary: Vec<u64>,
}

impl core::ops::Deref for MarkBits {
    type Target = BitSet;

    fn deref(&self) -> &BitSet {
        &self.bits
    }
}

impl MarkBits {
    pub(crate) fn resize(&mut self, len: usize) {
        self.bits.resize(len);
        let words = self.bits.words.len();
        self.summary.resize(words.div_ceil(64), 0);
        self.mask_summary_tail(words);
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        self.bits.truncate(len);
        let words = self.bits.words.len();
        self.summary.truncate(words.div_ceil(64));
        self.mask_summary_tail(words);
        self.summary.shrink_to_fit();
    }

    #[cfg(test)]
    pub(crate) fn capacity_bytes(&self) -> usize {
        self.bits.capacity_bytes() + self.summary.capacity() * size_of::<u64>()
    }

    pub(crate) fn clear(&mut self) {
        for (block, summary) in self.summary.iter_mut().enumerate() {
            let mut live = core::mem::take(summary);
            let base = block * 64;
            while live != 0 {
                let word = base + live.trailing_zeros() as usize;
                live &= live - 1;
                if let Some(entry) = self.bits.words.get_mut(word) {
                    *entry = 0;
                }
            }
        }
    }

    #[inline(always)]
    pub(crate) fn summary_word(&self, at: usize) -> u64 {
        self.summary.get(at).copied().unwrap_or(0)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn remove(&mut self, index: u32) {
        let word = (index >> 6) as usize;
        if let Some(entry) = self.bits.words.get_mut(word) {
            *entry &= !(1u64 << (index & 63));
            if *entry == 0
                && let Some(summary) = self.summary.get_mut(word >> 6)
            {
                *summary &= !(1u64 << (word & 63));
            }
        }
    }

    fn mask_summary_tail(&mut self, words: usize) {
        let rem = words & 63;
        if rem != 0
            && let Some(last) = self.summary.last_mut()
        {
            *last &= (1u64 << rem) - 1;
        }
    }
}

/// Mutable view of mark words and their summary for the hot drain paths.
pub(crate) struct MarkWords<'a>(pub(crate) &'a mut MarkBits);

impl<'a> MarkWords<'a> {
    #[inline(always)]
    pub(crate) fn mark(&mut self, raw: u32) -> bool {
        let word = (raw >> 6) as usize;
        let Some(entry) = self.0.bits.words.get_mut(word) else {
            return false;
        };
        let bit = 1u64 << (raw & 63);
        let prev = *entry;
        *entry = prev | bit;
        self.0.summary[word >> 6] |= 1u64 << (word & 63);
        prev & bit == 0
    }
}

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
        set.resize(300);
        assert!(set.contains(69) && set.insert(200));
        assert_eq!(set.last(), Some(200));
        set.remove(200);
        assert_eq!(set.last(), Some(69));
        set.truncate(70);
        assert!(set.contains(69) && !set.insert(200));
        assert_eq!(set.capacity_bytes(), 16);
        set.clear();
        assert!(!set.contains(69) && set.last().is_none());
    }

    #[test]
    fn set_bit_grows_on_demand_and_exposes_words() {
        let mut set = BitSet::default();
        assert!(set.is_empty());
        assert!(set.words().is_empty());
        set.set_bit(0);
        set.set_bit(130);
        assert!(!set.is_empty());
        assert_eq!(set.words().len(), 3);
        assert!(set.contains(0) && set.contains(130) && !set.contains(64));
        set.remove(130);
        assert!(!set.contains(130) && set.contains(0));
        set.truncate(1);
        assert_eq!(set.words().len(), 1);
        assert!(set.contains(0));
    }

    #[test]
    fn word_mut_and_words_mut_cover_in_bounds_and_ignore_past_end() {
        let mut set = BitSet::with_len(70);
        assert_eq!(set.words_mut().len(), 2);
        assert!(set.word_mut(128).is_none());
        let word = set.word_mut(69).expect("in range");
        *word |= 1 << (69 & 63);
        assert!(set.contains(69) && !set.contains(68));
        assert!(!set.insert(69));
    }

    #[test]
    fn missing_numbers_come_from_the_highest_down() {
        for len in [0, 1, 63, 64, 65, 130] {
            let mut set = BitSet::with_len(len);
            set.insert(1);
            set.insert(64);
            let mut absent = Vec::new();
            set.each_absent(len, |index| absent.push(index));
            let all = (0..len as u32).rev();
            let expected: Vec<u32> = all.filter(|index| ![1, 64].contains(index)).collect();
            assert_eq!(absent, expected, "{len}");
        }
        let mut absent = Vec::new();
        BitSet::default().each_absent(3, |index| absent.push(index));
        assert_eq!(absent, [2, 1, 0]);
    }
}
