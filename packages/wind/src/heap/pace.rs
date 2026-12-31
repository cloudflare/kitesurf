// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! When the next collection is due, and whether it has to look at more than the objects that
//! were created since the last one.

use super::MIN_GC_THRESHOLD;

/// Every collection has fixed costs, such as visiting the roots. In a small heap they would
/// come up for each few hundred kilobytes if young objects had no room of their own.
const MIN_YOUNG_BYTES: usize = 1024 * 1024;
/// Native small heaps store inline arrays in slab cells, so a 512 KiB young floor below
/// 2 MiB live prevents `Heap::cells` doubling without shifting medium or large-heap full GCs.
#[cfg(not(target_arch = "wasm32"))]
const SMALL_YOUNG_BYTES: usize = 512 * 1024;
#[cfg(not(target_arch = "wasm32"))]
const SMALL_HEAP_KEPT_MAX: usize = 2 * 1024 * 1024;
/// A young collection reads what survives and nothing else, so waiting for more garbage than this
/// saves hardly any time. It would only take memory, and a page has 128 MiB for everything.
const MAX_YOUNG_BYTES: usize = 4 * MIN_YOUNG_BYTES;
/// A small heap may double before the next full collection, and a larger one grows by three
/// sevenths. More garbage than that would make lists of many megabytes double as well.
const MAX_DOUBLING_BYTES: usize = 2 * 1024 * 1024;
/// After this many disappointing attempts in a row, one young collection is tried for every
/// fifteen full ones.
const MAX_MISSES: u8 = 4;
/// Initial and reset limit for new buffer backing bytes since the last full collection.
/// Scales to `owned / 8` on huge object heaps and learns up to 3/7 of live bytes if kept.
const MIN_BUFFER_LIMIT: usize = 4 * 1024 * 1024;
/// Heaps at or above this live size keep the normal 3/7 headroom so large peaks never grow.
/// Below it, growth-phase collections freeing under 1/45 back off to skip re-scanning live data.
const MAX_ADAPTIVE_LIVE: usize = 64 * 1024 * 1024;
/// Upper bound on the extra growth room granted after consecutive poor full collections.
/// Keeps initial ramp-ups like Splay below their steady-state peak.
const MAX_POOR_ROOM: usize = 27 * 1024 * 1024;

#[derive(Clone, Debug)]
pub(crate) struct Pace {
    full_at: usize,
    kept: usize,
    kept_live: usize,
    kept_buffers: usize,
    full_buffers: usize,
    buffer_limit: usize,
    buffer_at: usize,
    misses: u8,
    skips: u8,
    poor_fulls: u8,
    backed_off: bool,
    compile_after: usize,
    young_room: usize,
    peak_non_buffer: usize,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            full_at: 0,
            kept: 0,
            kept_live: 0,
            kept_buffers: 0,
            full_buffers: 0,
            buffer_limit: MIN_BUFFER_LIMIT,
            buffer_at: MIN_BUFFER_LIMIT,
            misses: 0,
            skips: 0,
            poor_fulls: 0,
            backed_off: false,
            compile_after: 0,
            young_room: MIN_YOUNG_BYTES,
            peak_non_buffer: 0,
        }
    }
}

impl Pace {
    /// Old objects only die in a full collection, so one is due when they have grown enough.
    /// The same goes for programs that keep most of what they create.
    pub(crate) fn wants_full(&self) -> bool {
        self.kept >= self.full_at || self.kept_buffers >= self.buffer_at || self.skips > 0
    }

    #[inline]
    fn min_young_bytes(&self) -> usize {
        #[cfg(target_arch = "wasm32")]
        {
            MIN_YOUNG_BYTES
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if !self.wants_full() && self.kept < SMALL_HEAP_KEPT_MAX {
                SMALL_YOUNG_BYTES
            } else {
                MIN_YOUNG_BYTES
            }
        }
    }

    pub(crate) fn buffer_at(&self) -> usize {
        self.buffer_at
    }

    pub(crate) fn non_buffer_next_at(&self) -> usize {
        if self.full_at == 0 {
            return MIN_GC_THRESHOLD;
        }
        let goal = if self.wants_full() {
            self.full_at
        } else {
            let young = (self.kept / 4).max(self.young_room).min(MAX_YOUNG_BYTES);
            self.full_at.min(self.kept.saturating_add(young))
        };
        goal.max(self.kept.saturating_add(self.min_young_bytes()))
    }

    pub(crate) fn full_at(&self) -> usize {
        self.full_at
    }

    pub(crate) fn compile_after(&self) -> usize {
        self.compile_after
    }

    pub(crate) fn back_off_compile(&mut self, external: usize) {
        self.compile_after = self.full_at.saturating_sub(external);
    }

    pub(crate) fn clear_compile_backoff(&mut self) {
        self.compile_after = 0;
    }

    /// There is room for new objects even if the old part has grown too much already. Two
    /// collections in a row would read all that is new twice, such as a script just loaded.
    pub(crate) fn next_at(&self) -> usize {
        let room = if self.wants_full() {
            self.full_at.saturating_sub(self.kept)
        } else {
            let young = (self.kept / 4).max(self.young_room).min(MAX_YOUNG_BYTES);
            self.full_at.saturating_sub(self.kept).min(young)
        };
        self.kept_live
            .saturating_add(room.max(self.min_young_bytes()))
    }

    /// `unmarked` is code and host memory that gives the heap no room to grow; `buffers` are
    /// backing bytes with their own limit. `young_died` ends a series of full collections.
    pub(crate) fn after_full(
        &mut self,
        bytes_before: usize,
        live: usize,
        unmarked: usize,
        buffers_before: usize,
        buffers: usize,
        young_died: bool,
    ) {
        let owned = live.saturating_sub(unmarked);
        let non_buffer = live.saturating_sub(buffers);
        let code_only = unmarked.saturating_sub(buffers);
        let non_buffer_before = bytes_before.saturating_sub(buffers_before);
        let prev_full_at = self.full_at;
        let freed = bytes_before.saturating_sub(live);
        let grew_to_limit = prev_full_at > 0 && non_buffer_before >= prev_full_at;
        let new_high = non_buffer_before >= self.peak_non_buffer;
        // Require <1/45 freed to enter adaptive backoff, but allow up to 1/16 once three
        // consecutive poor fulls at new highs proved a sustained growth ramp.
        let poor_limit = if self.poor_fulls >= 3 && new_high {
            16
        } else {
            45
        };
        let poor = grew_to_limit
            && self.misses >= 2
            && !young_died
            && live < MAX_ADAPTIVE_LIVE
            && owned > code_only.saturating_mul(4)
            && bytes_before > 0
            && freed.saturating_mul(poor_limit) < bytes_before;
        self.poor_fulls = if poor && new_high {
            self.poor_fulls.saturating_add(1)
        } else {
            0
        };
        if prev_full_at > 0 && non_buffer_before < MAX_ADAPTIVE_LIVE + MAX_POOR_ROOM {
            self.peak_non_buffer = self.peak_non_buffer.max(non_buffer_before);
        }
        if buffers_before >= self.buffer_at {
            let added = buffers_before.saturating_sub(self.full_buffers);
            let buf_freed = buffers_before.saturating_sub(buffers);
            let max_limit = (live / 7 * 3).max(MIN_BUFFER_LIMIT);
            if buf_freed.saturating_mul(8) < added {
                self.buffer_limit = self
                    .buffer_limit
                    .max(added)
                    .saturating_mul(4)
                    .min(max_limit);
            } else if buf_freed.saturating_mul(2) < added {
                self.buffer_limit = self
                    .buffer_limit
                    .max(added)
                    .saturating_mul(2)
                    .min(max_limit);
            } else {
                self.buffer_limit = MIN_BUFFER_LIMIT;
            }
        }
        self.kept = non_buffer;
        self.kept_live = live;
        self.kept_buffers = buffers;
        self.full_buffers = buffers;
        let mut room = (owned / 7 * 3).max(owned.min(MAX_DOUBLING_BYTES));
        if self.poor_fulls >= 2 {
            room = room.max(owned.min(MAX_POOR_ROOM));
            if self.poor_fulls >= 3 {
                self.backed_off = true;
            }
        }
        let mut full_at = (owned + room).max(MIN_GC_THRESHOLD) + code_only;
        // Retain headroom just under a backoff peak while the heap stays untrimmed and
        // non-generational, avoiding extra full marks regardless of absolute object size.
        if grew_to_limit
            && self.misses >= 2
            && !young_died
            && live < MAX_ADAPTIVE_LIVE
            && owned > code_only.saturating_mul(4)
        {
            let peak_goal = if poor && !new_high {
                self.peak_non_buffer / 8 * 7
            } else if self.backed_off && live.saturating_mul(2) >= self.peak_non_buffer {
                let cap = owned
                    .saturating_add(owned.min(MAX_POOR_ROOM))
                    .saturating_add(code_only);
                (self.peak_non_buffer / 32 * 31).min(cap)
            } else {
                self.backed_off = false;
                0
            };
            if peak_goal > full_at {
                full_at = peak_goal;
            }
        } else if young_died || live.saturating_mul(2) < self.peak_non_buffer {
            self.backed_off = false;
        }
        self.full_at = full_at;
        self.buffer_at = buffers.saturating_add(self.buffer_limit.max(owned / 8));
        self.skips = self.skips.saturating_sub(1);
        if young_died {
            self.misses = 0;
            self.skips = 0;
        }
        self.young_room = self.min_young_bytes();
    }

    /// A young collection that frees too little has done work that the next full one repeats. The
    /// pause between two attempts then doubles each time.
    pub(crate) fn after_young(&mut self, before: usize, live: usize, buffers: usize) {
        let buf_added = buffers.saturating_sub(self.kept_buffers);
        let young = before
            .saturating_sub(self.kept_live)
            .saturating_sub(buf_added);
        let freed = before.saturating_sub(live);
        self.kept = live.saturating_sub(buffers);
        self.kept_live = live;
        self.kept_buffers = buffers;
        if is_worth_it(freed, young) {
            self.misses = 0;
            self.poor_fulls = 0;
            self.backed_off = false;
            #[cfg(target_arch = "wasm32")]
            let young_cap = MAX_YOUNG_BYTES;
            // Native small heaps keep inline objects in slab cells, so capping young growth below
            // 2 MiB live prevents slab doubling without shifting medium or large-heap full GCs.
            #[cfg(not(target_arch = "wasm32"))]
            let young_cap = if self.kept < SMALL_HEAP_KEPT_MAX {
                (self.kept / 2).clamp(self.min_young_bytes(), MAX_YOUNG_BYTES)
            } else {
                MAX_YOUNG_BYTES
            };
            self.young_room = (self.young_room * 2).min(young_cap);
            return;
        }
        self.misses = (self.misses + 1).min(MAX_MISSES);
        self.skips = (1u8 << self.misses) - 1;
        self.young_room = (self.young_room / 2).max(self.min_young_bytes());
    }
}

/// Whether a young collection was right to come before a full one. Even if two thirds of the
/// young values survive, reading them takes less time than reading a whole heap a little sooner.
pub(super) fn is_worth_it(freed: usize, young: usize) -> bool {
    freed.saturating_mul(3) >= young
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    const MB: usize = 1024 * 1024;

    #[test]
    fn the_first_collection_is_full_and_the_next_ones_are_young() {
        let mut pace = Pace::default();
        assert!(pace.wants_full());
        pace.after_full(70 * MB, 70 * MB, 0, 0, 0, false);
        assert!(!pace.wants_full());
        assert_eq!((pace.next_at(), pace.full_at), (74 * MB, 100 * MB));
    }

    #[test]
    fn memory_of_the_host_adds_no_room_for_the_heap_itself() {
        let mut pace = Pace::default();
        pace.after_full(170 * MB, 170 * MB, 100 * MB, 0, 0, false);
        assert_eq!((pace.next_at(), pace.full_at), (174 * MB, 200 * MB));
        pace.after_young(200 * MB, 180 * MB, 0);
        assert!(!pace.wants_full());
        pace.after_full(100 * MB, 100 * MB, 100 * MB, 0, 0, false);
        assert_eq!(pace.next_at(), 100 * MB + MIN_YOUNG_BYTES);
        pace.after_young(101 * MB, 101 * MB, 0);
        assert!(pace.wants_full());
    }

    #[test]
    fn young_collections_go_on_until_the_old_part_has_grown() {
        let mut pace = Pace::default();
        pace.after_full(70 * MB, 70 * MB, 0, 0, 0, false);
        for (before, kept, next) in [(74, 72, 76), (90, 80, 84), (100, 90, 94), (110, 97, 100)] {
            pace.after_young(before * MB, kept * MB, 0);
            assert!(!pace.wants_full(), "{kept}");
            assert_eq!(pace.next_at(), next * MB);
        }
        pace.after_young(120 * MB, 101 * MB, 0);
        assert_eq!(pace.misses, 0);
        assert!(pace.wants_full());
        assert_eq!(pace.next_at(), 101 * MB + MIN_YOUNG_BYTES);
    }

    #[test]
    fn a_young_collection_is_worth_it_when_a_third_is_garbage() {
        for (kept, misses) in [(75, 0), (90, 0), (91, 1), (100, 1)] {
            let mut pace = Pace::default();
            pace.after_full(70 * MB, 70 * MB, 0, 0, 0, false);
            pace.after_young(100 * MB, kept * MB, 0);
            assert_eq!(pace.misses, misses, "{kept}");
        }
    }

    #[test]
    fn small_heaps_double_and_large_ones_grow_by_three_sevenths() {
        for (live, full_at) in [(1, 2), (2, 4), (7, 10), (21, 30), (70, 100)] {
            let mut pace = Pace::default();
            pace.after_full(live * MB, live * MB, 0, 0, 0, false);
            assert_eq!(pace.full_at.div_ceil(MB), full_at, "{live}");
        }
    }

    #[test]
    fn a_small_heap_leaves_room_for_young_objects() {
        let mut pace = Pace::default();
        pace.after_full(0, 0, 0, 0, 0, false);
        assert_eq!(pace.next_at(), pace.min_young_bytes());
        pace.after_young(MB, MB / 8, 0);
        assert!(!pace.wants_full());
        assert_eq!(pace.next_at(), MB / 8 + pace.min_young_bytes());
        pace.after_young(MB, MIN_GC_THRESHOLD, 0);
        assert!(pace.wants_full());
        assert_eq!(pace.next_at(), MIN_GC_THRESHOLD + MIN_YOUNG_BYTES);
    }

    #[test]
    fn a_young_collection_that_frees_too_little_is_not_followed_by_a_full_one_at_once() {
        let mut pace = Pace::default();
        pace.after_full(4 * MB, 4 * MB, 0, 0, 0, false);
        pace.after_young(7 * MB, 7 * MB, 0);
        assert!(pace.wants_full());
        assert_eq!(pace.next_at(), 7 * MB + MIN_YOUNG_BYTES);
        pace.after_full(7 * MB, 5 * MB, 0, 0, 0, false);
        assert!(!pace.wants_full());
    }

    #[test]
    fn young_objects_that_die_end_a_series_of_full_collections() {
        let mut pace = Pace::default();
        pace.after_full(70 * MB, 70 * MB, 0, 0, 0, false);
        for skips in [1, 3, 7] {
            while pace.wants_full() {
                pace.after_full(70 * MB, 70 * MB, 0, 0, 0, false);
            }
            pace.after_young(100 * MB, 100 * MB, 0);
            assert_eq!(pace.skips, skips);
        }
        pace.after_full(70 * MB, 70 * MB, 0, 0, 0, true);
        assert!(!pace.wants_full());
        pace.after_young(100 * MB, 100 * MB, 0);
        assert_eq!(pace.skips, 1);
    }

    #[test]
    fn a_program_that_keeps_everything_mostly_gets_full_collections() {
        let mut pace = Pace::default();
        pace.after_full(70 * MB, 70 * MB, 0, 0, 0, false);
        let mut fulls = Vec::new();
        for _ in 0..6 {
            pace.after_young(100 * MB, 100 * MB, 0);
            let mut count = 0;
            while pace.wants_full() {
                pace.after_full(70 * MB, 70 * MB, 0, 0, 0, false);
                count += 1;
            }
            fulls.push(count);
        }
        assert_eq!(fulls, [1, 3, 7, 15, 15, 15]);
        pace.after_young(100 * MB, 71 * MB, 0);
        assert!(!pace.wants_full());
        assert_eq!(pace.misses, 0);
    }

    #[test]
    fn buffers_add_no_object_headroom_and_learn_their_limit() {
        let mut pace = Pace::default();
        pace.after_full(240 * MB, 240 * MB, 200 * MB, 0, 200 * MB, false);
        assert_eq!(pace.full_at.div_ceil(MB), 58);
        assert_eq!(pace.buffer_at, 205 * MB);
        pace.after_young(248 * MB, 244 * MB, 204 * MB);
        assert_eq!(pace.misses, 0);
        assert!(!pace.wants_full());
        pace.after_full(314 * MB, 314 * MB, 274 * MB, 274 * MB, 274 * MB, false);
        assert_eq!(pace.buffer_limit, 314 * MB / 7 * 3);
        let target = pace.buffer_at;
        pace.after_full(
            (314 * MB).max(target),
            314 * MB,
            274 * MB,
            target,
            274 * MB,
            false,
        );
        assert_eq!(pace.buffer_limit, MIN_BUFFER_LIMIT);
        pace.after_full(100 * MB, 100 * MB, 20 * MB, 0, 20 * MB, false);
        assert_eq!(pace.buffer_at, 30 * MB);
        pace.after_full(110 * MB, 110 * MB, 30 * MB, 36 * MB, 32 * MB, false);
        assert_eq!(pace.buffer_limit, 32 * MB);
    }

    #[test]
    fn consecutive_poor_growth_fulls_back_off_below_adaptive_limit() {
        let mut pace = Pace::default();
        pace.after_full(MB, MB, 0, 0, 0, false);
        assert_eq!(pace.full_at, 2 * MB);
        pace.after_young(2 * MB, 2 * MB, 0);
        assert_eq!(pace.misses, 1);
        pace.after_full(3 * MB, 3 * MB, 0, 0, 0, false);
        assert_eq!(pace.poor_fulls, 0);
        assert_eq!(pace.full_at, 5 * MB);
        pace.after_young(4 * MB, 4 * MB, 0);
        assert_eq!(pace.misses, 2);
        pace.after_full(5 * MB, 5 * MB, 0, 0, 0, false);
        assert_eq!(pace.poor_fulls, 1);
        assert_eq!(pace.full_at, 5 * MB + 5 * MB / 7 * 3);
        let live = pace.full_at;
        pace.after_full(live, live, 0, 0, 0, false);
        assert_eq!(pace.poor_fulls, 2);
        assert_eq!(pace.full_at, live * 2);
        pace.after_full(40 * MB, 40 * MB, 0, 0, 0, false);
        assert_eq!(pace.full_at, 40 * MB + MAX_POOR_ROOM);
        let next = pace.full_at;
        pace.after_full(next, next, 0, 0, 0, false);
        assert_eq!(pace.poor_fulls, 0);
        assert_eq!(pace.full_at, next + next / 7 * 3);
    }

    #[test]
    fn regrowing_below_peak_jumps_to_seven_eighths_without_doubling() {
        let mut pace = Pace::default();
        pace.after_full(8 * MB, 8 * MB, 0, 0, 0, false);
        pace.after_full(16 * MB, 4 * MB, 0, 0, 0, false);
        assert_eq!(pace.peak_non_buffer, 16 * MB);
        assert_eq!(pace.full_at, 6 * MB);
        pace.after_young(5 * MB, 5 * MB, 0);
        pace.after_young(6 * MB, 6 * MB, 0);
        assert_eq!(pace.misses, 2);
        pace.after_full(6 * MB, 6 * MB, 0, 0, 0, false);
        assert_eq!(pace.poor_fulls, 0);
        assert_eq!(pace.full_at, 14 * MB);
        pace.after_full(14 * MB, 14 * MB, 0, 0, 0, false);
        assert_eq!(pace.poor_fulls, 0);
        assert_eq!(pace.full_at, 14 * MB + 14 * MB / 7 * 3);
    }

    #[test]
    fn code_heavy_or_freeing_full_does_not_trigger_poor_backoff() {
        let mut pace = Pace::default();
        pace.after_full(8 * MB, 8 * MB, 4 * MB, 0, 0, false);
        pace.after_young(9 * MB, 9 * MB, 0);
        pace.after_young(10 * MB, 10 * MB, 0);
        pace.after_full(16 * MB, 16 * MB, 4 * MB, 0, 0, false);
        assert_eq!(pace.poor_fulls, 0);

        let mut pace = Pace::default();
        pace.after_full(5 * MB, 5 * MB, 0, 0, 0, false);
        pace.after_young(6 * MB, 6 * MB, 0);
        pace.after_young(7 * MB, 7 * MB, 0);
        pace.after_full(10 * MB, 10 * MB - 400 * 1024, 0, 0, 0, false);
        assert_eq!(pace.poor_fulls, 0);

        let mut pace = Pace::default();
        pace.after_full(4 * MB, 4 * MB, 0, 0, 0, false);
        pace.after_young(5 * MB, 5 * MB, 0);
        pace.after_young(6 * MB, 6 * MB, 0);
        pace.after_full(6 * MB, 6 * MB, 0, 0, 0, false);
        assert_eq!(pace.poor_fulls, 1);
        pace.after_young(10 * MB, 7 * MB, 0);
        assert_eq!(pace.poor_fulls, 0);
    }

    #[test]
    fn untrimmed_backoff_peak_retains_headroom_without_byte_cliff() {
        let mut pace = Pace::default();
        pace.after_full(6 * MB, 6 * MB, 0, 0, 0, false);
        pace.after_young(7 * MB, 7 * MB, 0);
        pace.after_young(8 * MB, 8 * MB, 0);
        assert_eq!(pace.misses, 2);
        let t1 = pace.full_at;
        pace.after_full(t1, t1, 0, 0, 0, false);
        assert_eq!(pace.poor_fulls, 1);
        assert!(!pace.backed_off);
        let t2 = pace.full_at;
        pace.after_full(t2, t2, 0, 0, 0, false);
        assert_eq!(pace.poor_fulls, 2);
        assert!(!pace.backed_off);
        let t3 = pace.full_at;
        pace.after_full(t3, t3, 0, 0, 0, false);
        assert_eq!(pace.poor_fulls, 3);
        assert!(pace.backed_off);
        let t4 = pace.full_at;
        let live4 = t4 - t4 / 20;
        pace.after_full(t4, live4, 0, 0, 0, false);
        assert_eq!(pace.poor_fulls, 4);
        assert_eq!(pace.full_at, live4 + MAX_POOR_ROOM);
        let peak = pace.full_at;
        pace.after_full(peak, live4, 0, 0, 0, false);
        assert_eq!(pace.peak_non_buffer, peak);
        assert_eq!(pace.full_at, peak / 32 * 31);
        let next = pace.full_at;
        pace.after_full(next, live4, 0, 0, 0, false);
        assert_eq!(pace.full_at, peak / 32 * 31);

        let mut trimmed = pace.clone();
        trimmed.after_full(next, 20 * MB, 0, 0, 0, false);
        assert!(!trimmed.backed_off);
        assert_eq!(trimmed.full_at, 20 * MB + 20 * MB / 7 * 3);

        let mut generational = pace.clone();
        generational.after_full(next, live4, 0, 0, 0, true);
        assert!(!generational.backed_off);
        assert_eq!(generational.full_at, live4 + live4 / 7 * 3);

        let mut young_ok = pace.clone();
        young_ok.after_young(next, live4, 0);
        assert!(!young_ok.backed_off);

        let mut small = Pace::default();
        small.after_full(3 * MB, 3 * MB, 0, 0, 0, false);
        small.after_young(4 * MB, 4 * MB, 0);
        small.after_young(5 * MB, 5 * MB, 0);
        for _ in 0..4 {
            let lim = small.full_at;
            small.after_full(lim, lim, 0, 0, 0, false);
        }
        let small_peak = small.full_at;
        assert!(small_peak < MAX_ADAPTIVE_LIVE);
        let small_live = small_peak / 2;
        small.after_full(small_peak, small_live, 0, 0, 0, false);
        assert_eq!(small.full_at, small_peak / 32 * 31);

        let mut sub_adaptive = Pace::default();
        sub_adaptive.after_full(20 * MB, 20 * MB, 0, 0, 0, false);
        sub_adaptive.after_young(21 * MB, 21 * MB, 0);
        sub_adaptive.after_young(22 * MB, 22 * MB, 0);
        let limit = sub_adaptive.full_at;
        sub_adaptive.after_full(limit, 18 * MB, 0, 0, 0, false);
        assert_eq!(sub_adaptive.full_at, 18 * MB + 18 * MB / 7 * 3);

        let mut huge = Pace::default();
        huge.after_full(70 * MB, 70 * MB, 0, 0, 0, false);
        huge.after_young(71 * MB, 71 * MB, 0);
        huge.after_young(72 * MB, 72 * MB, 0);
        let huge_limit = huge.full_at;
        assert!(huge_limit >= MAX_ADAPTIVE_LIVE + MAX_POOR_ROOM);
        huge.after_full(huge_limit, 55 * MB, 0, 0, 0, false);
        assert_eq!(huge.peak_non_buffer, 0);
        assert_eq!(huge.full_at, 55 * MB + 55 * MB / 7 * 3);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn native_small_heap_young_room_scales_with_kept() {
        let mut pace = Pace::default();
        pace.after_full(MB, MB, 0, 0, 0, false);
        for _ in 0..4 {
            pace.after_young(MB + SMALL_YOUNG_BYTES, MB, 0);
        }
        assert_eq!(pace.young_room, SMALL_YOUNG_BYTES);
        assert_eq!(pace.next_at(), MB + SMALL_YOUNG_BYTES);

        let mut mid_small = Pace::default();
        mid_small.after_full(1536 * 1024, 1536 * 1024, 0, 0, 0, false);
        for _ in 0..4 {
            mid_small.after_young(1536 * 1024 + 768 * 1024, 1536 * 1024, 0);
        }
        assert_eq!(mid_small.young_room, 768 * 1024);

        let mut medium = Pace::default();
        medium.after_full(4 * MB, 4 * MB, 0, 0, 0, false);
        for _ in 0..4 {
            medium.after_young(8 * MB, 4 * MB, 0);
        }
        assert_eq!(medium.young_room, MAX_YOUNG_BYTES);
        medium.after_young(10 * MB, 10 * MB, 0);
        assert!(medium.wants_full());
        assert_eq!(medium.next_at(), 10 * MB + MIN_YOUNG_BYTES);

        let mut large = Pace::default();
        large.after_full(16 * MB, 16 * MB, 0, 0, 0, false);
        for _ in 0..4 {
            large.after_young(20 * MB, 16 * MB, 0);
        }
        assert_eq!(large.young_room, MAX_YOUNG_BYTES);
        assert_eq!(MIN_YOUNG_BYTES, MB);
        large.after_young(30 * MB, 25 * MB, 0);
        assert!(large.wants_full());
        assert_eq!(large.next_at(), 25 * MB + MIN_YOUNG_BYTES);
    }

    #[test]
    fn pace_size_stays_compact() {
        assert_eq!(
            core::mem::size_of::<Pace>(),
            11 * core::mem::size_of::<usize>()
        );
    }
}
