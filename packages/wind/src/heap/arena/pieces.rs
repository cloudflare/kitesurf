// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use core::ops::Range;
use alloc::vec::Vec;
use super::{Arena, ArenaMeta, BufferBytes};
use crate::heap::bits::{BitSet, take_highest};
pub(crate) const PIECE: usize = 4096;
#[derive(Clone, Debug)]
pub(crate) struct ArenaSweep {
    kept: BitSet,
    pub(crate) words: Range<usize>,
    recent: Vec<u32>,
    pub(crate) free_pending: usize,
    pub(crate) bytes_swept: usize,
}
impl<T: BufferBytes> Arena<T> {
    #[optimize(size)]
    pub(crate) fn start_sweep(&mut self) -> ArenaSweep {
        self.meta.swept = true;
        let len = self.slots.len();
        let free_pending = self.meta.unused;
        self.meta.free.clear();
        self.meta.unused = 0;
        self.meta.swept_len = len;
        let words = 0..len.div_ceil(64);
        let mut kept = self.meta.clean.clone();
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
    #[optimize(size)]
    pub(crate) fn sweep_some(
        &mut self,
        s: &mut ArenaSweep,
        n: usize,
        up: bool,
        mut f: impl FnMut(T),
    ) -> usize {
        let recent = &mut s.recent;
        recent.extend(self.meta.free.drain(self.meta.unused..));
        let mut spent = 0;
        while spent < n {
            let at = match up {
                true => s.words.next_back(),
                false => s.words.next(),
            };
            let Some(at) = at else { break };
            let mut absent = !s.kept.word(at);
            spent += 1 + absent.count_ones() as usize;
            while let Some(bit) = take_highest(&mut absent) {
                let raw = at as u32 * 64 + bit;
                if let Some(value) = self.slots.get_mut(raw as usize).and_then(Option::take) {
                    let bytes = value.buffer_bytes() + Self::SLOT_BYTES;
                    self.meta.bytes = self.meta.bytes.saturating_sub(bytes);
                    s.bytes_swept += bytes;
                    f(value);
                } else {
                    s.free_pending = s.free_pending.saturating_sub(1);
                }
                self.meta.free.push(raw);
            }
        }
        self.meta.unused = self.meta.free.len();
        spent
    }
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn make_room(&mut self, sweep: &mut ArenaSweep, mut freed: impl FnMut(T)) {
        while self.meta.unused == 0 && !sweep.words.is_empty() {
            self.sweep_some(sweep, PIECE, false, &mut freed);
        }
    }
    pub(crate) fn finish_sweep(&mut self, sweep: ArenaSweep) -> usize {
        debug_assert!(sweep.words.is_empty() && sweep.free_pending == 0);
        self.meta.free.extend(sweep.recent);
        sweep.bytes_swept
    }
    pub(crate) fn work_to_sweep(&self) -> usize {
        self.live_len().saturating_sub(self.meta.clean.count()) + self.slots.len() / 64
    }
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn trim_preserving_young(&mut self, at_once: bool) {
        let capacity = self.slots.capacity();
        if !self
            .meta
            .should_trim(self.slots.len(), capacity, Self::SLOT_BYTES, at_once)
        {
            return;
        }
        let mut young: Vec<u32> = self.meta.free.drain(self.meta.unused..).collect();
        young.extend(self.meta.swept_len as u32..self.slots.len() as u32);
        let last = self.slots.iter().rposition(Option::is_some);
        let len = last.unwrap_or(0) + 1;
        self.slots.truncate(len);
        let shrink = capacity >= len.saturating_mul(4);
        if shrink {
            self.slots.shrink_to_fit();
        }
        self.meta.free.clear();
        for raw in (1..len as u32).rev() {
            if self.get_raw(raw).is_none() {
                self.meta.free.push(raw);
            }
        }
        if shrink {
            self.meta.free.shrink_to_fit();
            self.meta.scratch.shrink_to_fit();
        }
        self.meta.finish_trim(len);
        young.retain(|&raw| (raw as usize) < len && self.slots[raw as usize].is_some());
        self.meta.free.extend(young);
    }
}

impl ArenaMeta {
    #[cold]
    #[inline(never)]
    pub(super) fn release_slot_preserving_young(&mut self, raw: u32) {
        // Drop `raw` from the handed-out tail if present so it is neither duplicated
        // in `free` nor revisited as a live young-sweep candidate.
        if let Some(pos) = self.free[self.unused..]
            .iter()
            .position(|&slot| slot == raw)
        {
            self.free.swap_remove(self.unused + pos);
        }
        let at = self.unused;
        if at < self.free.len() {
            let moved = self.free[at];
            self.free[at] = raw;
            self.free.push(moved);
        } else {
            self.free.push(raw);
        }
        self.unused = at + 1;
    }

    /// Verifies free-list uniqueness, handed-out disjointness, and live slot accounting.
    /// Shared across `Arena<T>` and `BufferArena` to avoid monomorphizing test checks.
    #[cfg(test)]
    pub(in crate::heap) fn check_free_list_invariants(
        &self,
        name: &str,
        slots_len: usize,
        is_live: impl Fn(usize) -> bool,
    ) {
        if slots_len == 0 {
            assert_eq!(self.unused, 0, "{name}: placeholder arena has unused slots");
            assert!(
                self.free.is_empty(),
                "{name}: placeholder arena has free entries",
            );
            return;
        }
        assert!(!is_live(0), "{name}: sentinel slot 0 must stay empty");
        assert!(
            self.swept_len <= slots_len,
            "{name}: swept_len {} exceeds slots len {slots_len}",
            self.swept_len,
        );
        assert!(
            self.unused <= self.free.len(),
            "{name}: unused {} exceeds free len {}",
            self.unused,
            self.free.len(),
        );
        if self.free.is_empty() {
            let live_count = (1..slots_len).filter(|&idx| is_live(idx)).count();
            assert_eq!(
                live_count,
                slots_len - 1,
                "{name}: empty free list with {} unallocated slots",
                (slots_len - 1) - live_count,
            );
            assert_eq!(self.live_len(slots_len), live_count);
            return;
        }
        let mut seen_free = BitSet::with_len(slots_len);
        for &raw in &self.free[..self.unused] {
            let idx = raw as usize;
            assert!(
                idx > 0 && idx < slots_len,
                "{name}: free slot {raw} out of bounds (len {slots_len})",
            );
            assert!(!is_live(idx), "{name}: free slot {raw} is still live");
            assert!(
                !seen_free.contains(raw),
                "{name}: duplicate free slot {raw}",
            );
            seen_free.insert(raw);
        }
        let mut seen_used = BitSet::with_len(slots_len);
        for &raw in &self.free[self.unused..] {
            let idx = raw as usize;
            assert!(
                idx > 0 && idx < slots_len,
                "{name}: handed-out slot {raw} out of bounds (len {slots_len})",
            );
            assert!(is_live(idx), "{name}: handed-out slot {raw} is empty");
            assert!(
                !seen_free.contains(raw),
                "{name}: slot {raw} is in both free and handed-out lists",
            );
            assert!(
                !seen_used.contains(raw),
                "{name}: duplicate handed-out slot {raw}",
            );
            seen_used.insert(raw);
        }
        let live_count = (1..slots_len).filter(|&idx| is_live(idx)).count();
        let none_count = slots_len - 1 - live_count;
        assert_eq!(
            self.unused, none_count,
            "{name}: unused {} != empty slot count {none_count}",
            self.unused,
        );
        assert_eq!(
            self.live_len(slots_len),
            live_count,
            "{name}: live_len {} != actual live slot count {live_count}",
            self.live_len(slots_len),
        );
    }
}

#[cfg(test)]
impl<T: BufferBytes> Arena<T> {
    /// Checks free-list uniqueness, handed-out disjointness, and exact `live_len`.
    /// Omitted from non-test builds so release codegen pays zero overhead.
    pub(crate) fn check_free_list_invariants(&self, name: &str) {
        self.meta
            .check_free_list_invariants(name, self.slots.len(), |idx| self.slots[idx].is_some());
    }
}
