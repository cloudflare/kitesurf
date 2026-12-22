// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The sweep after a large collection, in pieces. Nothing alive refers to a dead object. New ones
//! never get a cell on a page that is still to be swept, so there a cell without a mark is dead.

use std::collections::VecDeque;

use super::arena::Side;
use super::pages::Swept;
use super::{Heap, PAGE_SHIFT, SlabClass};
use crate::gc::free_contents;
use crate::gc::steps::MIN_INTERVAL;
use crate::value::ObjectId;

/// What one step of the sweep may cost. One is a cell that is looked at or freed, a value in an
/// arena that is freed, or 64 slots there without any. All of this should take about 1 ms.
pub(crate) const SWEEP_STEP: usize = 80_000;
/// Less than this is freed at once. Tests are too small for more than one step, but they should
/// run while something is still to be freed.
const MIN_WORK: usize = match cfg!(any(test, feature = "gc_zeal")) {
    true => 1,
    false => SWEEP_STEP,
};
/// The program may allocate this part of the dead bytes until everything is swept. So the heap
/// gets smaller all the time, and never exceeds the size it had when marking ended.
const ROOM: usize = 2;
/// The same as a part of the whole heap. A heap that is mostly dead would otherwise stay large for
/// a long time.
const MAX_ROOM: usize = 8;

#[derive(Clone, Debug)]
pub(crate) struct Unswept {
    /// The pages for each size of cells, in ascending order. New objects take the lowest one, and
    /// steps begin with the highest, so that high pages are the first to be empty.
    pages: [VecDeque<u32>; 4],
    full: bool,
    /// Numbers for `Pace`, from when marking ended. Dead bytes are part of `size`, and whatever is
    /// allocated during the sweep is not.
    bytes_before: usize,
    size: usize,
    external: usize,
    /// Bytes that have been freed with pages.
    /// The arenas count their own.
    freed: usize,
    room: usize,
    left: usize,
    live_bytes: usize,
    interval: usize,
}

impl Unswept {
    fn highest_page(&mut self) -> Option<u32> {
        let pages = self.pages.iter_mut();
        pages.max_by_key(|pages| pages.back().copied())?.pop_back()
    }
}

/// Runs `$body` for each arena whose slots are swept. The others only have slots that belong to
/// one object, and those are freed together with it.
macro_rules! each_shared_arena {
    ($heap:expr, |$arena:ident| $body:expr) => {
        [
            {
                let $arena = &$heap.strings.dynamic;
                $body
            },
            {
                let $arena = &$heap.symbols;
                $body
            },
            {
                let $arena = &$heap.bigints;
                $body
            },
            {
                let $arena = &$heap.upvalues;
                $body
            },
            {
                let $arena = &$heap.closures;
                $body
            },
        ]
    };
}

impl Heap {
    /// Leaves the sweep to later, and returns whether that is worth it. If not, nothing has
    /// changed. This has to follow the end of marking at once.
    pub(crate) fn begin_sweep(&mut self, full: bool, bytes_before: usize) -> bool {
        let objects = self.object_count();
        let dead = objects.saturating_sub(self.marks.count());
        let slots = each_shared_arena!(self, |arena| arena.work_to_sweep());
        let left = 2 * dead + slots.iter().sum::<usize>() + self.page_class.len();
        if left <= MIN_WORK {
            return false;
        }
        let (size, external) = (self.live_bytes(), self.external.bytes());
        let owned = size.saturating_sub(external) as u64;
        let dead_bytes = (owned * dead as u64 / objects.max(1) as u64) as usize;
        let room = (dead_bytes / ROOM).min(size / MAX_ROOM);
        let mut pages: [Vec<u32>; 4] = Default::default();
        for page in self.pages_to_sweep(full) {
            let class = self.page_class.get(page as usize).copied();
            if let Some(class) = class.and_then(SlabClass::from_u8) {
                pages[class.index()].push(page);
            }
        }
        pages.iter_mut().for_each(|pages| pages.sort_unstable());
        self.strings.begin_sweep(full);
        self.symbols.begin_sweep(full);
        self.bigints.begin_sweep(full);
        self.upvalues.begin_sweep(full);
        self.closures.begin_sweep(full);
        // Caches of ids are only valid within an epoch. This has to be a new one before any id can
        // be used again, and also before a cache can bring back something dead.
        self.shapes.bump_all_proto_epochs();
        self.note_collection();
        let unswept = Unswept {
            pages: pages.map(VecDeque::from),
            full,
            bytes_before,
            size,
            external,
            freed: 0,
            room,
            left,
            live_bytes: size,
            interval: MIN_INTERVAL,
        };
        self.plan_sweep(Box::new(unswept));
        true
    }

    #[inline]
    pub(crate) fn is_sweeping(&self) -> bool {
        self.unswept.is_some()
    }

    /// Frees as much as it has to for the sweep to be done in time. A program that has allocated a
    /// lot at once gets a longer step.
    pub(crate) fn sweep_step(&mut self) {
        let Some(unswept) = self.unswept.as_ref() else {
            return;
        };
        let grown = self.live_bytes().saturating_sub(unswept.live_bytes);
        let steps = (grown / unswept.interval).max(1);
        self.sweep_pieces(steps.saturating_mul(SWEEP_STEP));
    }

    /// Has to come before the next collection does anything with the marks. Usually there is
    /// nothing left by then.
    pub(crate) fn complete_sweep(&mut self) {
        if self.is_sweeping() {
            self.sweep_pieces(usize::MAX);
        }
    }

    pub(crate) fn sweep_pieces(&mut self, budget: usize) {
        let Some(mut unswept) = self.unswept.take() else {
            return;
        };
        let mut spent = self.sweep_arenas(budget);
        let mut is_done = false;
        while spent < budget && !is_done {
            match unswept.highest_page() {
                Some(page) => spent += self.sweep_counted(page, &mut unswept).cost(),
                None => is_done = true,
            }
        }
        self.longest_sweep_step = self.longest_sweep_step.max(spent);
        if is_done {
            self.end_sweep(&unswept);
        } else {
            unswept.left = unswept.left.saturating_sub(spent);
            self.plan_sweep(unswept);
        }
    }

    /// Text is the only thing here that can be large, so it comes first.
    fn sweep_arenas(&mut self, budget: usize) -> usize {
        let side = Side::High;
        let mut spent = self.strings.dynamic.sweep_some(budget, side, drop);
        spent += self
            .symbols
            .sweep_some(budget - spent.min(budget), side, drop);
        spent += self
            .bigints
            .sweep_some(budget - spent.min(budget), side, drop);
        spent += self
            .upvalues
            .sweep_some(budget - spent.min(budget), side, drop);
        let spare = &mut self.spare_lists;
        spent += self
            .closures
            .sweep_some(budget - spent.min(budget), side, |closure| {
                spare.keep(closure.upvalues);
            });
        spent
    }

    /// Finds a page with free cells for a new object among those that are still to be swept. Pages
    /// without any are full, and are done with that.
    pub(super) fn sweep_for_page(&mut self, class: SlabClass) {
        let Some(mut unswept) = self.unswept.take() else {
            return;
        };
        let freed_before = unswept.freed;
        while let Some(page) = unswept.pages[class.index()].pop_front() {
            let swept = self.sweep_counted(page, &mut unswept);
            unswept.left = unswept.left.saturating_sub(swept.cost());
            if swept.cells > 0 {
                break;
            }
        }
        // The next step is due after so many bytes have been allocated. That the heap has become
        // smaller here must not delay it.
        let freed = unswept.freed - freed_before;
        unswept.live_bytes = unswept.live_bytes.saturating_sub(freed);
        self.gc_threshold = self.gc_threshold.saturating_sub(freed);
        self.unswept = Some(unswept);
    }

    fn sweep_counted(&mut self, page: u32, unswept: &mut Unswept) -> Swept {
        let before = self.live_bytes();
        let swept = self.sweep_page(page, &mut |heap, id, header| {
            // What concerns the embedder is gone since marking ended, see `release_watched`.
            // There is nobody here to tell it.
            let handle = free_contents(heap, id, header);
            debug_assert!(handle.is_none() && !header.is_host(), "{id:?}");
        });
        unswept.freed += before.saturating_sub(self.live_bytes());
        swept
    }

    fn swept_bytes(&self, unswept: &Unswept) -> usize {
        let arenas = each_shared_arena!(self, |arena| arena.bytes_swept());
        unswept.freed + arenas.iter().sum::<usize>()
    }

    fn plan_sweep(&mut self, mut unswept: Box<Unswept>) {
        let live_bytes = self.live_bytes();
        let allocated = (live_bytes + self.swept_bytes(&unswept)).saturating_sub(unswept.size);
        let room = unswept.room.saturating_sub(allocated) as u64;
        let left = unswept.left.max(SWEEP_STEP) as u64;
        let interval = (room * SWEEP_STEP as u64 / left) as usize;
        unswept.interval = interval.max(MIN_INTERVAL);
        unswept.live_bytes = live_bytes;
        self.gc_threshold = live_bytes + unswept.interval;
        self.unswept = Some(unswept);
    }

    /// Only now it is known how much is alive. The next collection is due as if everything had been
    /// freed when marking ended.
    fn end_sweep(&mut self, unswept: &Unswept) {
        debug_assert!(each_shared_arena!(self, |arena| arena.is_swept()) == [true; 5]);
        let live = unswept.size.saturating_sub(self.swept_bytes(unswept));
        self.set_pace(unswept.full, unswept.bytes_before, live, unswept.external);
    }

    /// Whether `id` is dead and only waits to be freed.
    /// Everything else that it could be asked says what it was when it died.
    pub(super) fn is_condemned(&self, id: ObjectId) -> bool {
        self.unswept.as_ref().is_some_and(|unswept| {
            let page = id.raw() >> PAGE_SHIFT;
            let mut pages = unswept.pages.iter();
            !self.marks.contains(id.raw()) && pages.any(|pages| pages.binary_search(&page).is_ok())
        })
    }

    /// Returns the largest cost of one step of any sweep so far, in the unit of `SWEEP_STEP`. This
    /// is there to be measured, and nothing depends on it.
    pub fn longest_sweep_step(&self) -> usize {
        self.longest_sweep_step
    }
}
