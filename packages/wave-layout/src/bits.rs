// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Dense bitset keyed by zero-based id.

/// A dense bitset by zero-based id. Empty until an id is inserted.
#[derive(Clone, Debug, Default)]
pub(crate) struct DenseBits {
    words: Vec<u64>,
}

/// Words per growth block, so a run of nearby ids reallocates once.
const BITS_BLOCK_WORDS: usize = 8;

impl DenseBits {
    /// Grow to hold `words` words, rounding the room up to a whole block.
    fn grow(&mut self, words: usize) {
        if self.words.len() < words {
            let target = words.div_ceil(BITS_BLOCK_WORDS) * BITS_BLOCK_WORDS;
            self.words.resize(target, 0);
        }
    }

    pub(crate) fn insert(&mut self, bit: u32) -> bool {
        let bit = bit as usize;
        self.grow(bit / 64 + 1);
        let mask = 1u64 << (bit % 64);
        let word = &mut self.words[bit / 64];
        let is_new = *word & mask == 0;
        *word |= mask;
        is_new
    }

    pub(crate) fn remove(&mut self, bit: u32) {
        let bit = bit as usize;
        if let Some(word) = self.words.get_mut(bit / 64) {
            *word &= !(1u64 << (bit % 64));
        }
    }

    pub(crate) fn contains(&self, bit: u32) -> bool {
        let bit = bit as usize;
        self.words
            .get(bit / 64)
            .is_some_and(|word| word & (1u64 << (bit % 64)) != 0)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.words.iter().all(|&word| word == 0)
    }

    /// Forget every id, keeping the room the words grew for.
    pub(crate) fn clear(&mut self) {
        self.words.clear();
    }

    pub(crate) fn shrink(&mut self) {
        self.words.shrink_to_fit();
    }

    /// One more than the highest id that was set, or zero when none was.
    pub(crate) fn last_set(&self) -> usize {
        for (at, &word) in self.words.iter().enumerate().rev() {
            if word != 0 {
                return at * 64 + 64 - word.leading_zeros() as usize;
            }
        }
        0
    }

    /// Drop the trailing words when `slots` ids leave more than half the bitset unused.
    pub(crate) fn trim_to(&mut self, slots: usize) {
        let needed = slots.div_ceil(64);
        if self.words.len() > needed + needed / 2 + 2 {
            self.words.truncate(needed);
            self.words.shrink_to_fit();
        }
    }

    /// Every id that is set, in increasing order.
    pub(crate) fn indices(&self) -> impl Iterator<Item = u32> + '_ {
        self.words.iter().enumerate().flat_map(|(at, &word)| {
            let mut bits = word;
            std::iter::from_fn(move || {
                if bits == 0 {
                    return None;
                }
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                Some(u32::try_from(at * 64 + bit).ok()?)
            })
        })
    }
}
