// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! When the next collection is due, and whether it has to look at more than the objects that
//! were created since the last one.

use super::MIN_GC_THRESHOLD;

/// Every collection has fixed costs, such as visiting the roots. In a small heap they would
/// come up for each few hundred kilobytes if young objects had no room of their own.
const MIN_YOUNG_BYTES: usize = 1024 * 1024;
/// A young collection reads what survives and nothing else, so waiting for more garbage than this
/// saves hardly any time. It would only take memory, and a page has 128 MiB for everything.
const MAX_YOUNG_BYTES: usize = 4 * MIN_YOUNG_BYTES;
/// A small heap may double before the next full collection, and a larger one grows by three
/// sevenths. More garbage than that would make lists of many megabytes double as well.
const MAX_DOUBLING_BYTES: usize = 2 * 1024 * 1024;
/// After this many disappointing attempts in a row, one young collection is tried for every
/// fifteen full ones.
const MAX_MISSES: u32 = 4;

#[derive(Clone, Debug)]
pub(crate) struct Pace {
    full_at: usize,
    kept: usize,
    misses: u32,
    skips: u32,
    compile_after: usize,
    young_room: usize,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            full_at: 0,
            kept: 0,
            misses: 0,
            skips: 0,
            compile_after: 0,
            young_room: MIN_YOUNG_BYTES,
        }
    }
}

impl Pace {
    /// Old objects only die in a full collection, so one is due when they have grown enough.
    /// The same goes for programs that keep most of what they create.
    pub(crate) fn wants_full(&self) -> bool {
        self.kept >= self.full_at || self.skips > 0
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
        let goal = if self.wants_full() {
            self.full_at
        } else {
            let room = (self.kept / 4).max(self.young_room).min(MAX_YOUNG_BYTES);
            self.full_at.min(self.kept + room)
        };
        goal.max(self.kept + MIN_YOUNG_BYTES)
    }

    /// `external` is what the host holds for wrappers, which gives the heap no room to grow.
    /// `young_died` ends a series of full collections, as pages keep little once they have loaded.
    pub(crate) fn after_full(&mut self, live: usize, external: usize, young_died: bool) {
        self.kept = live;
        self.young_room = MIN_YOUNG_BYTES;
        let owned = live.saturating_sub(external);
        let room = (owned / 7 * 3).max(owned.min(MAX_DOUBLING_BYTES));
        self.full_at = (owned + room).max(MIN_GC_THRESHOLD) + external;
        self.skips = self.skips.saturating_sub(1);
        if young_died {
            self.misses = 0;
            self.skips = 0;
        }
    }

    /// A young collection that frees too little has done work that the next full one repeats. The
    /// pause between two attempts then doubles each time.
    pub(crate) fn after_young(&mut self, before: usize, live: usize) {
        let young = before.saturating_sub(self.kept);
        let freed = before.saturating_sub(live);
        self.kept = live;
        if is_worth_it(freed, young) {
            self.misses = 0;
            self.young_room = (self.young_room * 2).min(MAX_YOUNG_BYTES);
            return;
        }
        self.young_room = (self.young_room / 2).max(MIN_YOUNG_BYTES);
        self.misses = (self.misses + 1).min(MAX_MISSES);
        self.skips = (1 << self.misses) - 1;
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

    const MB: usize = 1024 * 1024;

    #[test]
    fn the_first_collection_is_full_and_the_next_ones_are_young() {
        let mut pace = Pace::default();
        assert!(pace.wants_full());
        pace.after_full(70 * MB, 0, false);
        assert!(!pace.wants_full());
        assert_eq!((pace.next_at(), pace.full_at), (74 * MB, 100 * MB));
    }

    #[test]
    fn memory_of_the_host_adds_no_room_for_the_heap_itself() {
        let mut pace = Pace::default();
        pace.after_full(170 * MB, 100 * MB, false);
        assert_eq!((pace.next_at(), pace.full_at), (174 * MB, 200 * MB));
        pace.after_young(200 * MB, 180 * MB);
        assert!(!pace.wants_full());
        pace.after_full(100 * MB, 100 * MB, false);
        assert_eq!(pace.next_at(), 100 * MB + MIN_YOUNG_BYTES);
        pace.after_young(101 * MB, 101 * MB);
        assert!(pace.wants_full());
    }

    #[test]
    fn young_collections_go_on_until_the_old_part_has_grown() {
        let mut pace = Pace::default();
        pace.after_full(70 * MB, 0, false);
        for (before, kept, next) in [(74, 72, 76), (90, 80, 84), (100, 90, 94), (110, 97, 100)] {
            pace.after_young(before * MB, kept * MB);
            assert!(!pace.wants_full(), "{kept}");
            assert_eq!(pace.next_at(), next * MB);
        }
        pace.after_young(120 * MB, 101 * MB);
        assert_eq!(pace.misses, 0);
        assert!(pace.wants_full());
        assert_eq!(pace.next_at(), 101 * MB + MIN_YOUNG_BYTES);
    }

    #[test]
    fn a_young_collection_is_worth_it_when_a_third_is_garbage() {
        for (kept, misses) in [(75, 0), (90, 0), (91, 1), (100, 1)] {
            let mut pace = Pace::default();
            pace.after_full(70 * MB, 0, false);
            pace.after_young(100 * MB, kept * MB);
            assert_eq!(pace.misses, misses, "{kept}");
        }
    }

    #[test]
    fn small_heaps_double_and_large_ones_grow_by_three_sevenths() {
        for (live, full_at) in [(1, 2), (2, 4), (7, 10), (21, 30), (70, 100)] {
            let mut pace = Pace::default();
            pace.after_full(live * MB, 0, false);
            assert_eq!(pace.full_at.div_ceil(MB), full_at, "{live}");
        }
    }

    #[test]
    fn a_small_heap_leaves_room_for_young_objects() {
        let mut pace = Pace::default();
        pace.after_full(0, 0, false);
        assert_eq!(pace.next_at(), MIN_YOUNG_BYTES);
        pace.after_young(MB, MB / 8);
        assert!(!pace.wants_full());
        assert_eq!(pace.next_at(), MB / 8 + MIN_YOUNG_BYTES);
        pace.after_young(MB, MIN_GC_THRESHOLD);
        assert!(pace.wants_full());
        assert_eq!(pace.next_at(), MIN_GC_THRESHOLD + MIN_YOUNG_BYTES);
    }

    #[test]
    fn a_young_collection_that_frees_too_little_is_not_followed_by_a_full_one_at_once() {
        let mut pace = Pace::default();
        pace.after_full(4 * MB, 0, false);
        pace.after_young(7 * MB, 7 * MB);
        assert!(pace.wants_full());
        assert_eq!(pace.next_at(), 7 * MB + MIN_YOUNG_BYTES);
        pace.after_full(5 * MB, 0, false);
        assert!(!pace.wants_full());
    }

    #[test]
    fn young_objects_that_die_end_a_series_of_full_collections() {
        let mut pace = Pace::default();
        pace.after_full(70 * MB, 0, false);
        for skips in [1, 3, 7] {
            while pace.wants_full() {
                pace.after_full(70 * MB, 0, false);
            }
            pace.after_young(100 * MB, 100 * MB);
            assert_eq!(pace.skips, skips);
        }
        pace.after_full(70 * MB, 0, true);
        assert!(!pace.wants_full());
        pace.after_young(100 * MB, 100 * MB);
        assert_eq!(pace.skips, 1);
    }

    #[test]
    fn a_program_that_keeps_everything_mostly_gets_full_collections() {
        let mut pace = Pace::default();
        pace.after_full(70 * MB, 0, false);
        let mut fulls = Vec::new();
        for _ in 0..6 {
            pace.after_young(100 * MB, 100 * MB);
            let mut count = 0;
            while pace.wants_full() {
                pace.after_full(70 * MB, 0, false);
                count += 1;
            }
            fulls.push(count);
        }
        assert_eq!(fulls, [1, 3, 7, 15, 15, 15]);
        pace.after_young(100 * MB, 71 * MB);
        assert!(!pace.wants_full());
        assert_eq!(pace.misses, 0);
    }
}
