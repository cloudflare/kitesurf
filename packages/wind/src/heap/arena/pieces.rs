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

    #[cold]
    #[inline(never)]
    pub(crate) fn sweep_full_lazy(&mut self, mut freed: impl FnMut(T)) {
        self.free.clear();
        let len = self.slots.len();
        let Self {
            slots,
            free,
            clean,
            bytes,
            ..
        } = self;
        clean.each_absent(len, |raw| {
            if raw == 0 {
                return;
            }
            if let Some(value) = slots.get_mut(raw as usize).and_then(Option::take) {
                *bytes = bytes.saturating_sub(value.buffer_bytes() + Self::SLOT_BYTES);
                freed(value);
            }
            free.push(raw);
        });
        self.unused = self.free.len();
        self.swept_len = len;
    }

    pub(crate) fn trim_preserving_young(&mut self, at_once: bool) {
        let mut needed = core::mem::take(&mut self.needed);
        if at_once {
            needed = self.live_len();
        }
        let capacity = self.slots.capacity();
        let is_small = capacity * Self::SLOT_BYTES < super::MIN_TRIM_BYTES;
        if is_small || (needed + 1) * 4 > capacity {
            return;
        }
        let mut young: Vec<u32> = self.free.drain(self.unused..).collect();
        young.extend(self.swept_len as u32..self.slots.len() as u32);
        let last = self.slots.iter().rposition(Option::is_some);
        let len = last.unwrap_or(0) + 1;
        self.slots.truncate(len);
        self.slots.shrink_to_fit();
        self.clean.truncate(len);
        self.free = (1..len as u32)
            .rev()
            .filter(|&raw| self.get_raw(raw).is_none())
            .collect();
        self.unused = self.free.len();
        young.retain(|&raw| (raw as usize) < len && self.slots[raw as usize].is_some());
        self.free.extend(young);
        self.swept_len = len;
    }
}
