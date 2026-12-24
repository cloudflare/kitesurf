// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::collections::VecDeque;

use super::arena::PIECE;
use super::{Heap, ObjHeader, PAGE_SHIFT, SlabClass};
use crate::value::ObjectId;

pub(crate) const SWEEP_STEP: usize = 40_000;
const MIN_WORK: usize = 64_000;
const MIN_STRING_WORK: usize = PIECE / 4;
const MIN_INTERVAL: usize = 64 * 1024;
const MAX_STEP_MULT: usize = 4;

#[derive(Clone, Default)]
pub(crate) struct Phases {
    pub(crate) watched: super::watched::Watched,
    pub(crate) unswept: Option<Box<Unswept>>,
    pub(crate) marking: Option<Box<crate::gc::Marking>>,
    pub(crate) last_marked_nodes: usize,
    pub(crate) last_followed: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct Unswept {
    pages: [VecDeque<u32>; 4],
    finish: (usize, bool, usize),
    size: usize,
    freed: usize,
    room: usize,
    left: usize,
    live_bytes: usize,
    interval: usize,
}

impl Unswept {
    fn highest_page(&mut self) -> Option<u32> {
        self.pages
            .iter_mut()
            .max_by_key(|pages| pages.back().copied())?
            .pop_back()
    }

    fn has_pages(&self) -> bool {
        self.pages.iter().any(|pages| !pages.is_empty())
    }
}

impl Heap {
    fn has_dead_external(&self) -> bool {
        self.external.has_dead_buffers(&self.array_buffers)
            || self.typed_arrays.live_len() > self.typed_arrays.clean_count()
    }

    pub(crate) fn note_collection(&mut self) {
        self.gc_count += 1;
        self.allocs_since_gc = [0; 4];
    }

    pub(crate) fn set_pace(
        &mut self,
        full: bool,
        bytes_before: usize,
        live: usize,
        external: usize,
        young_died: bool,
    ) {
        if full {
            self.pace.after_full(live, external, young_died);
            if bytes_before.saturating_sub(live).saturating_mul(8) >= bytes_before {
                self.pace.clear_compile_backoff();
            }
        } else {
            self.pace.after_young(bytes_before, live);
        }
        let due = self.pace.next_at();
        self.gc_threshold = self.first_step_at(due, live);
        self.expect_growth();
    }

    pub(crate) fn collect_again_at(&mut self, threshold: usize) {
        self.gc_threshold = threshold;
        self.expect_growth();
    }

    pub(crate) fn try_begin_sweep(
        &mut self,
        bytes_before: usize,
        young_died: bool,
        dispose: &mut impl FnMut(&mut Self, ObjectId, &ObjHeader),
    ) -> Option<usize> {
        let marked = self.marks.count();
        let dead = self.object_count().saturating_sub(marked);
        let string_work = self.strings.dynamic.work_to_sweep();
        if 2 * dead + string_work + self.page_class.len() <= MIN_WORK {
            return None;
        }
        let released = self.release_watched_full(dispose);
        let mut pages: [Vec<u32>; 4] = Default::default();
        self.reset_active_pages_for_full_sweep();
        for (page, &byte) in self.page_class.iter().enumerate().skip(1) {
            if let Some(class) = SlabClass::from_u8(byte) {
                pages[class.index()].push(page as u32);
            }
        }
        if self.has_dead_external() {
            for page in pages[0].drain(..).rev() {
                let _ = self.sweep_page_eager(page, dispose);
            }
            if self.has_dead_external() {
                for page in pages[1..]
                    .iter_mut()
                    .flat_map(|pages| pages.drain(..).rev())
                {
                    let _ = self.sweep_page_eager(page, dispose);
                }
            }
        }
        self.symbols.sweep_full_lazy(drop);
        self.bigints.sweep_full_lazy(drop);
        self.upvalues.sweep_full_lazy(drop);
        let spare = &mut self.spare_lists;
        self.closures
            .sweep_full_lazy(|closure| spare.keep(closure.upvalues));
        if !self.strings.shared.is_empty() {
            let external = &mut self.external;
            self.strings
                .sweep_shared_full(|text| external.keep_text(&text));
        } else {
            self.strings.begin_sweep();
            if string_work <= MIN_STRING_WORK {
                self.strings.sweep_some(usize::MAX);
            }
        }
        // Bump prototype epochs before any dead id can be reused by on-demand page sweeping.
        // May be skipped only if no object with `FLAG_IS_PROTO` is unmarked on any unswept page.
        self.shapes.bump_all_proto_epochs();
        self.note_collection();
        if !pages.iter().any(|pages| !pages.is_empty()) && self.strings.unswept.is_none() {
            self.trim(false);
            let live = self.live_bytes();
            self.set_pace(true, bytes_before, live, self.external.bytes(), young_died);
            return Some(released);
        }
        let objects = self.object_count();
        let (size, external) = (self.live_bytes(), self.external.bytes());
        let owned = size.saturating_sub(external) as u64;
        let est_live = (owned * marked as u64 / objects.max(1) as u64) as usize;
        let strings = &self.strings;
        let rem = strings
            .unswept
            .as_ref()
            .map_or(0, |_| strings.dynamic.work_to_sweep());
        let page_count: usize = pages.iter().map(Vec::len).sum();
        let unswept = Unswept {
            pages: pages.map(VecDeque::from),
            finish: (bytes_before, young_died, external),
            size,
            freed: 0,
            room: (est_live / 7 * 3 / 2).max(MIN_INTERVAL),
            left: 2 * objects.saturating_sub(marked) + rem + page_count,
            live_bytes: size,
            interval: MIN_INTERVAL,
        };
        self.plan_sweep(Box::new(unswept));
        Some(released)
    }

    pub(crate) fn sweep_step(&mut self) {
        let Some(unswept) = self.phases.unswept.as_ref() else {
            return;
        };
        let live = self.live_bytes();
        let grown = live.saturating_sub(unswept.live_bytes);
        let allocated = (live + self.swept_bytes(unswept)).saturating_sub(unswept.size);
        let mut steps = (grown / unswept.interval).max(1);
        if unswept.room > 0 && allocated >= unswept.room {
            steps = steps.max(2);
        }
        self.sweep_pieces(steps.min(MAX_STEP_MULT).saturating_mul(SWEEP_STEP));
    }

    pub(crate) fn complete_sweep(&mut self) {
        if self.phases.unswept.is_some() {
            self.sweep_pieces(usize::MAX);
        }
    }

    pub(crate) fn sweep_pieces(&mut self, budget: usize) {
        let Some(mut unswept) = self.phases.unswept.take() else {
            return;
        };
        let mut spent = 0;
        if unswept.has_pages() {
            let before = self.live_bytes();
            while spent < budget {
                let Some(page) = unswept.highest_page() else {
                    break;
                };
                let swept = self.sweep_lazy_page(page);
                spent += 1 + swept.cells + swept.freed;
            }
            unswept.freed += before.saturating_sub(self.live_bytes());
        }
        if self.strings.unswept.is_some() && (spent < budget || !unswept.has_pages()) {
            let rest = if budget == usize::MAX {
                usize::MAX
            } else {
                budget.saturating_sub(spent)
            };
            let (string_spent, freed) = self.strings.sweep_some(rest);
            spent += string_spent;
            unswept.freed += freed.unwrap_or(0);
        }
        if self.sweep_done(&unswept) {
            self.end_sweep(&unswept);
        } else {
            unswept.left = unswept.left.saturating_sub(spent);
            self.plan_sweep(unswept);
        }
    }

    pub(super) fn sweep_for_page(&mut self, class: SlabClass) {
        let Some(mut unswept) = self.phases.unswept.take() else {
            return;
        };
        let before = self.live_bytes();
        while let Some(page) = unswept.pages[class.index()].pop_front() {
            let swept = self.sweep_lazy_page(page);
            unswept.left = unswept.left.saturating_sub(1 + swept.cells + swept.freed);
            if swept.cells > 0 {
                break;
            }
        }
        self.record_demand_freed(unswept, before);
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn sweep_for_buffer(&mut self, size: usize) {
        let Some(mut unswept) = self.phases.unswept.take() else {
            return;
        };
        let before = self.live_bytes();
        while !self.has_free_buffer(size) {
            let Some(page) = unswept.highest_page() else {
                break;
            };
            let swept = self.sweep_lazy_page(page);
            unswept.left = unswept.left.saturating_sub(1 + swept.cells + swept.freed);
        }
        self.record_demand_freed(unswept, before);
    }

    fn record_demand_freed(&mut self, mut unswept: Box<Unswept>, before: usize) {
        let freed = before.saturating_sub(self.live_bytes());
        unswept.freed += freed;
        unswept.live_bytes = unswept.live_bytes.saturating_sub(freed);
        self.gc_threshold = self.gc_threshold.saturating_sub(freed);
        if self.sweep_done(&unswept) {
            self.gc_threshold = 0;
        }
        self.phases.unswept = Some(unswept);
    }

    fn sweep_done(&self, unswept: &Unswept) -> bool {
        let strings = &self.strings;
        !unswept.has_pages()
            && strings
                .unswept
                .as_ref()
                .is_none_or(|sweep| sweep.words.is_empty())
    }

    fn swept_bytes(&self, unswept: &Unswept) -> usize {
        unswept.freed
            + self
                .strings
                .unswept
                .as_ref()
                .map_or(0, |sweep| sweep.bytes_swept)
    }

    fn plan_sweep(&mut self, mut unswept: Box<Unswept>) {
        let live_bytes = self.live_bytes();
        let allocated = (live_bytes + self.swept_bytes(&unswept)).saturating_sub(unswept.size);
        let room = unswept.room.saturating_sub(allocated) as u64;
        let left = unswept.left.max(SWEEP_STEP) as u64;
        unswept.interval = ((room * SWEEP_STEP as u64 / left) as usize).max(MIN_INTERVAL);
        unswept.live_bytes = live_bytes;
        self.gc_threshold = live_bytes + unswept.interval;
        self.expect_growth();
        self.phases.unswept = Some(unswept);
    }

    fn end_sweep(&mut self, unswept: &Unswept) {
        debug_assert!(self.strings.unswept.is_none());
        let live = unswept.size.saturating_sub(self.swept_bytes(unswept));
        self.trim(false);
        let (bytes_before, young_died, external) = unswept.finish;
        self.set_pace(true, bytes_before, live, external, young_died);
    }

    pub(super) fn is_condemned(&self, id: ObjectId) -> bool {
        let Some(unswept) = self.phases.unswept.as_ref() else {
            return false;
        };
        if self.marks.contains(id.raw()) {
            return false;
        }
        let page = id.raw() >> PAGE_SHIFT;
        let class = self
            .page_class
            .get(page as usize)
            .copied()
            .and_then(SlabClass::from_u8);
        class.is_some_and(|class| unswept.pages[class.index()].binary_search(&page).is_ok())
    }
}
