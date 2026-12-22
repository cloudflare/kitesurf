// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sweeps an arena in pieces while the program goes on. Until its turn comes, a dead value stays in
//! its slot, and new values only get slots that a sweep has been to or that were added since.

use core::ops::Range;

use super::{Arena, BufferBytes};
use crate::heap::bits::{BitSet, take_highest};

/// How much a value that finds no free slot sweeps to get one. It then has some for the next ones
/// as well.
const PIECE: usize = 256;

/// Where to go on. New values take from the low side, so that the free slots at the end of a sweep
/// are in the order that a sweep in one go leaves.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Low,
    High,
}

/// The slots that a sweep has not been to yet: those in `listed` from `next` on, and those that
/// `words` of `kept` stand for.
#[derive(Clone, Debug)]
pub(super) struct Unswept {
    /// What was alive when marking ended. `Arena::clean` cannot tell for long, because a write
    /// takes the flag away and the value is as alive as before.
    kept: BitSet,
    listed: Vec<u32>,
    next: usize,
    words: Range<usize>,
}

impl Unswept {
    fn next_word(&mut self, side: Side) -> Option<usize> {
        match side {
            Side::Low => self.words.next(),
            Side::High => self.words.next_back(),
        }
    }
}

impl<T: BufferBytes> Arena<T> {
    /// Has to follow the end of marking at once, before anything can write to a value or add one.
    /// Everything that is not clean by then is dead.
    pub(crate) fn begin_sweep(&mut self, full: bool) {
        debug_assert!(self.unswept.is_none());
        let len = self.slots.len();
        let mut listed = core::mem::take(&mut self.recent);
        listed.extend(self.free.drain(self.unused..));
        let mut first = self.swept_len;
        if full {
            // Nobody may get a slot in the part that is still to be swept, or it would be taken for
            // a dead one there. The sweep finds the free slots again.
            listed.clear();
            self.free.clear();
            self.unused = 0;
            first = 1;
        }
        let words = first / 64..len.div_ceil(64);
        let mut kept = self.clean.clone();
        kept.resize(len);
        for raw in (words.start * 64..first).chain(len..words.end * 64) {
            kept.insert(raw as u32);
        }
        self.swept_len = len;
        self.bytes_swept = 0;
        self.unswept = Some(Box::new(Unswept {
            kept,
            listed,
            next: 0,
            words,
        }));
    }

    /// Looks at slots until that and freeing them has cost `budget`, hands the dead values to
    /// `freed` and returns the cost. One value or 64 slots without any count as one.
    pub(crate) fn sweep_some(
        &mut self,
        budget: usize,
        side: Side,
        mut freed: impl FnMut(T),
    ) -> usize {
        let Some(mut unswept) = self.unswept.take() else {
            return 0;
        };
        self.recent.extend(self.free.drain(self.unused..));
        let mut spent = 0;
        let is_done = loop {
            if spent >= budget {
                break false;
            }
            spent += 1;
            if let Some(&raw) = unswept.listed.get(unswept.next) {
                unswept.next += 1;
                if !unswept.kept.contains(raw) {
                    self.release(raw, &mut freed);
                }
                continue;
            }
            let Some(at) = unswept.next_word(side) else {
                break true;
            };
            let mut absent = !unswept.kept.word(at);
            spent += absent.count_ones() as usize;
            while let Some(bit) = take_highest(&mut absent) {
                self.release(at as u32 * 64 + bit, &mut freed);
            }
        };
        self.unused = self.free.len();
        if !is_done {
            self.unswept = Some(unswept);
        }
        spent
    }

    fn release(&mut self, raw: u32, freed: &mut impl FnMut(T)) {
        if let Some(value) = self.slots.get_mut(raw as usize).and_then(Option::take) {
            let bytes = value.buffer_bytes();
            self.bytes = self.bytes.saturating_sub(bytes);
            self.bytes_swept += bytes;
            self.live = self.live.saturating_sub(1);
            freed(value);
        }
        self.free.push(raw);
    }

    /// Whether the next value needs a free slot that only a sweep can find. Without one the arena
    /// would grow, although it has room.
    #[inline(always)]
    pub(crate) fn needs_sweep(&self) -> bool {
        self.unused == 0 && self.unswept.is_some()
    }

    #[cold]
    #[inline(never)]
    pub(super) fn make_room(&mut self) {
        self.make_room_with(drop);
    }

    pub(crate) fn make_room_with(&mut self, mut freed: impl FnMut(T)) {
        while self.needs_sweep() {
            self.sweep_some(PIECE, Side::Low, &mut freed);
        }
    }

    pub(crate) fn is_swept(&self) -> bool {
        self.unswept.is_none()
    }

    /// Bytes that the last sweep has freed so far.
    /// That includes what new values have swept to get a slot.
    pub(crate) fn bytes_swept(&self) -> usize {
        self.bytes_swept
    }

    /// Returns how many values are dead and how many times 64 slots there are. Only right after
    /// marking, when everything alive is clean.
    pub(crate) fn work_to_sweep(&self) -> usize {
        self.live.saturating_sub(self.clean.count()) + self.slots.len() / 64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::Value;

    /// Values come and go while the arena is swept. No slot may be given out twice, and every
    /// value that was marked or added since has to stay.
    #[test]
    fn values_that_come_and_go_during_a_sweep_keep_their_slots() {
        for (full, side) in [
            (true, Side::Low),
            (true, Side::High),
            (false, Side::Low),
            (false, Side::High),
        ] {
            let mut arena: Arena<Vec<Value>> = Arena::new();
            let list = |id: usize| vec![Value::from_i32(id as i32)];
            let mut alive: Vec<(u32, usize)> = Vec::new();
            for round in 0..6 {
                arena.begin_collection(full || round == 0, |_, _| {});
                alive.retain(|&(raw, id)| {
                    let stays = id % 3 != round % 3 || (!full && round > 0 && arena.is_clean(raw));
                    if stays {
                        arena.settle(raw);
                    }
                    stays
                });
                arena.begin_sweep(full || round == 0);
                for step in 0..200 {
                    let id = round * 1000 + step;
                    alive.push((arena.alloc_raw(list(id)), id));
                    // A write takes the mark, and the sweep must not mind.
                    let (raw, old) = alive[step * 7 % alive.len()];
                    arena.get_raw_mut(raw).expect("alive")[0] = Value::from_i32(old as i32);
                    arena.sweep_some(step % 4, side, drop);
                }
                arena.sweep_some(usize::MAX, side, drop);
                assert!(arena.is_swept());
                assert_eq!(arena.live_len(), alive.len());
                assert!(arena.accounting_exact());
                for &(raw, id) in &alive {
                    assert_eq!(arena.get_raw(raw), Some(&list(id)), "{round}");
                }
            }
            assert!(arena.slots_len() < 1200, "{} slots", arena.slots_len());
        }
    }
}
