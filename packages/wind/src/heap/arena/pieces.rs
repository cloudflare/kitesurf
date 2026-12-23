// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sweeps a shared arena in bounded portions after a full collection.
//! Slots stay untouched until swept, and new values reuse only swept or newly appended slots.

use core::ops::Range;

use super::{Arena, BufferBytes};
use crate::heap::bits::{BitSet, take_highest};

// Larger than a single slab page so string-heavy loops stay on the fast free-list path.
// Still finishes in well under a millisecond to keep allocation pauses short.
pub(crate) const PIECE: usize = 4096;

// Allocations pull from the low end so freed slots refill densely from the front.
// Background steps sweep from the high end so trailing space becomes trimmable first.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Low,
    High,
}

#[derive(Clone, Debug)]
pub(crate) struct ArenaSweep {
    kept: BitSet,
    words: Range<usize>,
    recent: Vec<u32>,
    free_pending: usize,
    bytes_swept: usize,
}

impl ArenaSweep {
    pub(crate) fn is_done(&self) -> bool {
        self.words.is_empty()
    }

    pub(crate) fn free_pending(&self) -> usize {
        self.free_pending
    }

    pub(crate) fn bytes_swept(&self) -> usize {
        self.bytes_swept
    }

    fn next_word(&mut self, side: Side) -> Option<usize> {
        match side {
            Side::Low => self.words.next(),
            Side::High => self.words.next_back(),
        }
    }
}

impl<T: BufferBytes> Arena<T> {
    pub(crate) fn start_sweep(&mut self) -> ArenaSweep {
        let len = self.slots.len();
        let free_pending = self.unused;
        self.free.clear();
        self.unused = 0;
        self.swept_len = len;
        let words = 0..len.div_ceil(64);
        let mut kept = self.clean.clone();
        kept.resize(len);
        kept.insert(0);
        for raw in len..words.end * 64 {
            kept.insert(raw as u32);
        }
        ArenaSweep {
            kept,
            words,
            recent: Vec::new(),
            free_pending,
            bytes_swept: 0,
        }
    }

    pub(crate) fn sweep_some(
        &mut self,
        sweep: &mut ArenaSweep,
        budget: usize,
        side: Side,
        mut freed: impl FnMut(T),
    ) -> usize {
        sweep.recent.extend(self.free.drain(self.unused..));
        let mut spent = 0;
        while spent < budget {
            let Some(at) = sweep.next_word(side) else {
                break;
            };
            let mut absent = !sweep.kept.word(at);
            spent += 1 + absent.count_ones() as usize;
            while let Some(bit) = take_highest(&mut absent) {
                let raw = at as u32 * 64 + bit;
                if let Some(value) = self.slots.get_mut(raw as usize).and_then(Option::take) {
                    let bytes = value.buffer_bytes() + Self::SLOT_BYTES;
                    self.bytes = self.bytes.saturating_sub(bytes);
                    sweep.bytes_swept += bytes;
                    freed(value);
                } else {
                    sweep.free_pending = sweep.free_pending.saturating_sub(1);
                }
                self.free.push(raw);
            }
        }
        self.unused = self.free.len();
        spent
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn make_room(&mut self, sweep: &mut ArenaSweep, mut freed: impl FnMut(T)) {
        while self.unused == 0 && !sweep.is_done() {
            self.sweep_some(sweep, PIECE, Side::Low, &mut freed);
        }
    }

    pub(crate) fn finish_sweep(&mut self, sweep: ArenaSweep) -> usize {
        debug_assert!(sweep.is_done() && sweep.free_pending == 0);
        self.free.extend(sweep.recent);
        sweep.bytes_swept
    }

    pub(crate) fn clean_count(&self) -> usize {
        self.clean.count()
    }

    pub(crate) fn work_to_sweep(&self) -> usize {
        self.live_len().saturating_sub(self.clean.count()) + self.slots.len() / 64
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;
    use crate::heap::{Arena, BufferBytes};
    use crate::value::Value;

    fn run_side(side: Side) {
        let mut arena: Arena<Vec<Value>> = Arena::new();
        let mut live: BTreeMap<u32, u32> = BTreeMap::new();
        let mut next_tag = 0u32;
        for round in 0..6 {
            for _ in 0..64 {
                let tag = next_tag;
                next_tag += 1;
                let raw = arena.alloc_raw(vec![Value::from_i32(tag as i32)]);
                live.insert(raw, tag);
            }
            arena.begin_collection(true, |_, _| {});
            let mut expected = BTreeMap::new();
            let mut settled = BTreeSet::new();
            for (&raw, &tag) in &live {
                if tag % 3 != 0 {
                    assert!(arena.settle(raw).is_some(), "round {round} raw {raw}");
                    expected.insert(raw, tag);
                    settled.insert(raw);
                }
            }
            let mut sweep = arena.start_sweep();
            while !sweep.is_done() {
                for _ in 0..8 {
                    let tag = next_tag;
                    next_tag += 1;
                    let value = vec![Value::from_i32(tag as i32)];
                    let bytes = value.buffer_bytes();
                    let raw = arena.alloc_with_fallback(value, bytes, |arena| {
                        arena.make_room(&mut sweep, drop);
                    });
                    assert!(expected.insert(raw, tag).is_none());
                }
                if let Some(&raw) = settled.iter().find(|raw| expected.contains_key(*raw)) {
                    let tag = expected[&raw];
                    assert!(arena.is_clean(raw));
                    let slot = arena.get_raw_mut(raw).expect("survivor");
                    assert_eq!(slot.as_slice(), &[Value::from_i32(tag as i32)]);
                    drop(slot);
                    assert!(!arena.is_clean(raw));
                }
                arena.sweep_some(&mut sweep, 23, side, drop);
            }
            assert!(sweep.is_done());
            arena.finish_sweep(sweep);
            assert_eq!(arena.live_len(), expected.len());
            assert!(arena.accounting_exact());
            let actual: Vec<(u32, u32)> = arena
                .iter_live()
                .map(|(raw, value)| (raw, value[0].as_i32().expect("tag") as u32))
                .collect();
            assert_eq!(actual, expected.into_iter().collect::<Vec<_>>());
            live = actual.into_iter().collect();
            let slots = arena.slots_len();
            assert!(slots < 1200, "round {round}: {slots}");
        }
    }

    #[test]
    fn values_that_come_and_go_during_a_sweep_keep_their_slots() {
        run_side(Side::Low);
        run_side(Side::High);
    }

    #[test]
    fn young_sweep_after_lazy_full_sweep_and_trim_reclaims_new_slots() {
        let mut arena: Arena<Vec<Value>> = Arena::new();
        let slots: Vec<u32> = (0..10_000)
            .map(|_| arena.alloc_raw(vec![Value::TRUE]))
            .collect();
        arena.begin_collection(true, |_, _| {});
        for &raw in &slots[..100] {
            assert!(arena.settle(raw).is_some());
        }
        let mut sweep = arena.start_sweep();
        let mut young = Vec::new();
        for index in 0..50 {
            let value = vec![Value::from_i32(index)];
            let bytes = value.buffer_bytes();
            let raw = arena.alloc_with_fallback(value, bytes, |arena| {
                arena.make_room(&mut sweep, drop);
            });
            young.push(raw);
            arena.sweep_some(&mut sweep, PIECE, Side::High, drop);
        }
        while !sweep.is_done() {
            arena.sweep_some(&mut sweep, PIECE, Side::High, drop);
        }
        arena.finish_sweep(sweep);
        arena.trim(false);
        arena.trim(false);
        assert_eq!(arena.live_len(), 150);
        arena.begin_collection(false, |_, _| {});
        assert_eq!(arena.sweep(false, drop), 50);
        assert_eq!(arena.live_len(), 100);
        assert!(arena.accounting_exact());
        assert!(young.iter().all(|&raw| arena.get_raw(raw).is_none()));
        assert!(slots[..100].iter().all(|&raw| arena.get_raw(raw).is_some()));
    }
}
