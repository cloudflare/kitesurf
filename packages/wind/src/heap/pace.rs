// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! When the next collection is due, and whether it has to look at more than the objects that
//! were created since the last one.

use super::MIN_GC_THRESHOLD;

/// Every collection has fixed costs, such as visiting the roots. In a small heap they would
/// come up for each few hundred kilobytes if young objects had no room of their own.
const MIN_YOUNG_BYTES: usize = 1024 * 1024;
/// A small heap may double before the next full collection, because it is small enough. More
/// than this much extra garbage would bring pages of about 100 MiB too close to the limit.
const MAX_DOUBLING_BYTES: usize = 16 * 1024 * 1024;
/// After this many disappointing attempts in a row, one young collection is tried for every
/// fifteen full ones.
const MAX_MISSES: u32 = 4;

#[derive(Clone, Debug, Default)]
pub(crate) struct Pace {
    young_at: usize,
    full_at: usize,
    kept: usize,
    misses: u32,
    skips: u32,
}

impl Pace {
    /// Old objects only die in a full collection, so one is due when they have grown enough.
    /// The same goes for programs that keep most of what they create.
    pub(crate) fn wants_full(&self) -> bool {
        self.kept >= self.full_at || self.skips > 0
    }

    /// There is room for new objects even if the old part has grown too much already. Two
    /// collections in a row would read all that is new twice, such as a script just loaded.
    pub(crate) fn next_at(&self) -> usize {
        let goal = if self.wants_full() {
            self.full_at
        } else {
            let grown = self.kept + self.kept / 8;
            self.young_at.max(grown).min(self.full_at)
        };
        goal.max(self.kept + MIN_YOUNG_BYTES)
    }

    /// `external` is the part of `live` that the host holds for wrappers. It counts as it is,
    /// because one large buffer is no reason to let the heap itself grow by as much.
    /// `young_died` ends a series of full collections early: a page keeps nearly everything while
    /// it loads and nearly nothing afterwards, and must not pay for the first part in the second.
    pub(crate) fn after_full(&mut self, live: usize, external: usize, young_died: bool) {
        self.kept = live;
        let owned = live.saturating_sub(external);
        let room = (owned / 7 * 4).max(owned.min(MAX_DOUBLING_BYTES));
        self.young_at = (owned.saturating_mul(10) / 7).max(MIN_GC_THRESHOLD) + external;
        self.full_at = (owned + room).max(MIN_GC_THRESHOLD) + external;
        self.skips = self.skips.saturating_sub(1);
        if young_died {
            self.misses = 0;
            self.skips = 0;
        }
    }

    /// A young collection that frees less than half of the young bytes has done work that the
    /// next full one repeats. The pause between two attempts then doubles each time.
    pub(crate) fn after_young(&mut self, before: usize, live: usize) {
        let young = before.saturating_sub(self.kept);
        let freed = before.saturating_sub(live);
        self.kept = live;
        if freed.saturating_mul(2) >= young {
            self.misses = 0;
            return;
        }
        self.misses = (self.misses + 1).min(MAX_MISSES);
        self.skips = (1 << self.misses) - 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: usize = 1024 * 1024;

    #[test]
    fn the_first_collection_is_full_and_sets_the_same_threshold_as_ever() {
        let mut pace = Pace::default();
        assert!(pace.wants_full());
        pace.after_full(70 * MB, 0, false);
        assert!(!pace.wants_full());
        assert_eq!(pace.next_at(), 100 * MB);
    }

    #[test]
    fn memory_of_the_host_adds_no_room_for_the_heap_itself() {
        let mut pace = Pace::default();
        pace.after_full(170 * MB, 100 * MB, false);
        assert_eq!(pace.next_at(), 200 * MB);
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
        for (before, kept, next) in [(100, 80, 100), (100, 88, 100), (112, 96, 108)] {
            pace.after_young(before * MB, kept * MB);
            assert!(!pace.wants_full(), "{kept}");
            assert_eq!(pace.next_at(), next * MB);
        }
        pace.after_young(120 * MB, 104 * MB);
        assert!(!pace.wants_full());
        let full_at = pace.full_at;
        assert_eq!(pace.next_at(), full_at);
        pace.after_young(130 * MB, 110 * MB);
        assert_eq!(pace.misses, 0);
        assert!(pace.wants_full());
        assert_eq!(pace.next_at(), 110 * MB + MIN_YOUNG_BYTES);
    }

    #[test]
    fn small_heaps_double_and_large_ones_grow_by_four_sevenths() {
        for (live, full_at) in [(1, 2), (7, 14), (16, 32), (21, 37), (28, 44), (70, 110)] {
            let mut pace = Pace::default();
            pace.after_full(live * MB, 0, false);
            assert_eq!(pace.full_at.div_ceil(MB), full_at, "{live}");
            assert!(pace.young_at <= pace.full_at);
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
