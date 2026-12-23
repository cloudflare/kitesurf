// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lazy sweeping after a GC-due full collection, bounded per step and on page demand.
//! Marks stay intact until the sweep finishes, so unmarked cells on unswept pages are dead.

use std::collections::VecDeque;

use super::arena::PIECE;
use super::{Heap, ObjHeader, PAGE_SHIFT, SlabClass};
use crate::value::ObjectId;

// Work units per background sweep step (1 per dead/free cell, 1 per freed owner, 1 per dead slot).
// Chosen so each step stays near ~0.5-1 ms while keeping total step count low on large heaps.
pub(crate) const SWEEP_STEP: usize = 40_000;
const MIN_OBJECTS: usize = 100_000;
const MIN_LIVE_BYTES: usize = 16 * 1024 * 1024;
const MIN_WORK: usize = 64_000;
const MIN_STRING_WORK: usize = PIECE / 4;
const MIN_INTERVAL: usize = 64 * 1024;
const MAX_STEP_MULT: usize = 4;

#[derive(Clone, Debug)]
pub(crate) struct Unswept {
    pages: [VecDeque<u32>; 4],
    bytes_before: usize,
    young_died: bool,
    size: usize,
    external: usize,
    freed: usize,
    strings_freed: usize,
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

    fn has_pages(&self) -> bool {
        self.pages.iter().any(|pages| !pages.is_empty())
    }
}

impl Heap {
    pub(crate) fn wants_lazy_sweep(&self, bytes_before: usize) -> bool {
        !cfg!(feature = "gc_zeal")
            && self.object_count() >= MIN_OBJECTS
            && bytes_before >= MIN_LIVE_BYTES
    }

    // Defers a full sweep when enough work remains, returning the objects freed early.
    // Any dead external ArrayBuffer or TypedArray sweeps Class0 eagerly so host views stay exact.
    pub(crate) fn try_begin_sweep(
        &mut self,
        bytes_before: usize,
        young_died: bool,
        dispose: &mut impl FnMut(&mut Self, ObjectId, &ObjHeader),
    ) -> Option<usize> {
        let marked = self.marks.count();
        let dead = self.object_count().saturating_sub(marked);
        let string_work = self.strings.dynamic.work_to_sweep();
        let left = 2 * dead + string_work + self.page_class.len();
        if left <= MIN_WORK {
            return None;
        }
        let released = self.release_watched_full(dispose);
        let mut pages: [Vec<u32>; 4] = Default::default();
        self.reset_active_pages_for_full_sweep();
        for page in 1..self.page_class.len() as u32 {
            if let Some(class) = self
                .page_class
                .get(page as usize)
                .copied()
                .and_then(SlabClass::from_u8)
            {
                pages[class.index()].push(page);
            }
        }
        let sweep_class0 = self.external.has_dead_buffers(&self.array_buffers)
            || self.typed_arrays.live_len() > self.typed_arrays.clean_count();
        if sweep_class0 {
            for page in pages[SlabClass::Class0.index()].drain(..).rev() {
                self.sweep_page(page, dispose);
            }
            if self.external.has_dead_buffers(&self.array_buffers)
                || self.typed_arrays.live_len() > self.typed_arrays.clean_count()
            {
                for class_pages in &mut pages[1..] {
                    for page in class_pages.drain(..).rev() {
                        self.sweep_page(page, dispose);
                    }
                }
            }
        }
        self.symbols.sweep(true, drop);
        self.bigints.sweep(true, drop);
        self.upvalues.sweep(true, drop);
        let spare = &mut self.spare_lists;
        self.closures
            .sweep(true, |closure| spare.keep(closure.upvalues));
        if string_work > MIN_STRING_WORK {
            self.strings.begin_sweep();
        } else {
            self.strings.sweep(true);
        }
        self.shapes.bump_all_proto_epochs();
        self.note_collection();
        if !pages.iter().any(|p| !p.is_empty()) && self.strings.unswept.is_none() {
            self.trim(false);
            let live = self.live_bytes();
            self.set_pace(true, bytes_before, live, self.external.bytes(), young_died);
            return Some(released);
        }
        let objects = self.object_count();
        let dead = objects.saturating_sub(marked);
        let (size, external) = (self.live_bytes(), self.external.bytes());
        let owned = size.saturating_sub(external) as u64;
        let est_live = (owned * marked as u64 / objects.max(1) as u64) as usize;
        let room = (est_live / 7 * 3 / 2).max(MIN_INTERVAL);
        let remaining_strings = if self.strings.unswept.is_some() {
            self.strings.dynamic.work_to_sweep()
        } else {
            0
        };
        let page_count: usize = pages.iter().map(Vec::len).sum();
        let left = 2 * dead + remaining_strings + page_count;
        let unswept = Unswept {
            pages: pages.map(VecDeque::from),
            bytes_before,
            young_died,
            size,
            external,
            freed: 0,
            strings_freed: 0,
            room,
            left,
            live_bytes: size,
            interval: MIN_INTERVAL,
        };
        self.plan_sweep(Box::new(unswept));
        Some(released)
    }

    #[inline(always)]
    pub(crate) fn is_sweeping(&self) -> bool {
        self.unswept.is_some()
    }

    pub(crate) fn sweep_step(&mut self) {
        let Some(unswept) = self.unswept.as_ref() else {
            return;
        };
        let grown = self.live_bytes().saturating_sub(unswept.live_bytes);
        let allocated =
            (self.live_bytes() + self.swept_bytes(unswept)).saturating_sub(unswept.size);
        let mut steps = (grown / unswept.interval).max(1);
        if unswept.room > 0 && allocated >= unswept.room {
            steps = steps.max(2);
        }
        self.sweep_pieces(steps.min(MAX_STEP_MULT).saturating_mul(SWEEP_STEP));
    }

    pub(crate) fn complete_sweep(&mut self) {
        if self.is_sweeping() {
            self.sweep_pieces(usize::MAX);
        }
    }

    pub(crate) fn sweep_pieces(&mut self, budget: usize) {
        let Some(mut unswept) = self.unswept.take() else {
            return;
        };
        let (mut spent, freed) = self.strings.sweep_some(budget);
        if let Some(bytes) = freed {
            unswept.strings_freed += bytes;
        }
        if self.strings.unswept.is_none() {
            let before = self.live_bytes();
            while spent < budget {
                let Some(page) = unswept.highest_page() else {
                    break;
                };
                spent += self.sweep_lazy_page(page).cost();
            }
            unswept.freed += before.saturating_sub(self.live_bytes());
        }
        let is_done = self.strings.unswept.is_none() && !unswept.has_pages();
        if is_done {
            self.end_sweep(&unswept);
        } else {
            unswept.left = unswept.left.saturating_sub(spent);
            self.plan_sweep(unswept);
        }
    }

    // Sweeps the lowest unswept pages of `class` until one yields a free cell for allocation.
    // Does not call `end_sweep` here so `trim_pages` cannot drop the page about to be popped.
    pub(super) fn sweep_for_page(&mut self, class: SlabClass) {
        let Some(mut unswept) = self.unswept.take() else {
            return;
        };
        let before = self.live_bytes();
        while let Some(page) = unswept.pages[class.index()].pop_front() {
            let swept = self.sweep_lazy_page(page);
            unswept.left = unswept.left.saturating_sub(swept.cost());
            if swept.cells > 0 {
                break;
            }
        }
        self.record_demand_freed(unswept, before);
    }

    // Sweeps unswept Class0 pages on demand until an elements slot is freed for reuse.
    // Avoids growing `elements.slots` during lazy sweep without cancelling the sweep.
    #[cold]
    #[inline(never)]
    pub(crate) fn sweep_for_elements(&mut self) {
        let Some(mut unswept) = self.unswept.take() else {
            return;
        };
        let before = self.live_bytes();
        let class0 = SlabClass::Class0.index();
        while !self.elements.slots.has_free_slot() {
            let Some(page) = unswept.pages[class0].pop_front() else {
                break;
            };
            let swept = self.sweep_lazy_page(page);
            unswept.left = unswept.left.saturating_sub(swept.cost());
        }
        while !self.elements.slots.has_free_slot() {
            let Some(page) = unswept.highest_page() else {
                break;
            };
            let swept = self.sweep_lazy_page(page);
            unswept.left = unswept.left.saturating_sub(swept.cost());
        }
        self.record_demand_freed(unswept, before);
    }

    // Sweeps unswept pages up to one step budget until a free overflow buffer of `size` appears.
    // Keeps overflow pages from growing while dead owners still sit on unswept pages.
    #[cold]
    #[inline(never)]
    pub(crate) fn sweep_for_buffer(&mut self, size: usize) {
        let Some(mut unswept) = self.unswept.take() else {
            return;
        };
        let before = self.live_bytes();
        while !self.has_free_buffer(size) {
            let Some(page) = unswept.highest_page() else {
                break;
            };
            let swept = self.sweep_lazy_page(page);
            unswept.left = unswept.left.saturating_sub(swept.cost());
        }
        self.record_demand_freed(unswept, before);
    }

    fn record_demand_freed(&mut self, mut unswept: Box<Unswept>, before: usize) {
        let freed = before.saturating_sub(self.live_bytes());
        unswept.freed += freed;
        unswept.live_bytes = unswept.live_bytes.saturating_sub(freed);
        self.gc_threshold = self.gc_threshold.saturating_sub(freed);
        if !unswept.has_pages() && self.strings.unswept.as_ref().is_none_or(|s| s.is_done()) {
            self.gc_threshold = 0;
        }
        self.unswept = Some(unswept);
    }

    fn swept_bytes(&self, unswept: &Unswept) -> usize {
        unswept.freed
            + unswept.strings_freed
            + self.strings.unswept.as_ref().map_or(0, |s| s.bytes_swept())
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
        self.expect_growth();
        self.unswept = Some(unswept);
    }

    // Runs `trim` and updates `Pace` only once every page and shared arena has finished sweeping.
    // `live` is the post-mark survivor size, so allocations during sweep count toward the next GC.
    fn end_sweep(&mut self, unswept: &Unswept) {
        debug_assert!(self.strings.unswept.is_none());
        let live = unswept.size.saturating_sub(self.swept_bytes(unswept));
        self.trim(false);
        self.set_pace(
            true,
            unswept.bytes_before,
            live,
            unswept.external,
            unswept.young_died,
        );
    }

    pub(super) fn is_condemned(&self, id: ObjectId) -> bool {
        let Some(unswept) = self.unswept.as_ref() else {
            return false;
        };
        if self.marks.contains(id.raw()) {
            return false;
        }
        let page = id.raw() >> PAGE_SHIFT;
        let Some(class) = self
            .page_class
            .get(page as usize)
            .copied()
            .and_then(SlabClass::from_u8)
        else {
            return false;
        };
        unswept.pages[class.index()].binary_search(&page).is_ok()
    }
}
