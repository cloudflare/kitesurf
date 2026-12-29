// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::collections::VecDeque;
use alloc::boxed::Box;
use alloc::vec::Vec;
use super::arena::PIECE;
use super::pages::Swept;
use super::{Heap, PAGE_SHIFT, SLAB_CLASSES, SlabClass};
use crate::branchless::branchless_lower_bound;
use crate::value::ObjectId;
const MIN_OBJECTS: usize = if cfg!(feature = "lazy_sweep_zeal") {
    1
} else {
    100_000
};
const MIN_LIVE_BYTES: usize = if cfg!(feature = "lazy_sweep_zeal") {
    0
} else {
    16 * 1024 * 1024
};
const SWEEP_STEP: usize = if cfg!(feature = "lazy_sweep_zeal") {
    16
} else {
    40_000
};
const MIN_WORK: usize = if cfg!(feature = "lazy_sweep_zeal") {
    0
} else {
    64_000
};
const MIN_STRING_WORK: usize = if cfg!(feature = "lazy_sweep_zeal") {
    0
} else {
    PIECE / 4
};
const MIN_INTERVAL: usize = if cfg!(feature = "lazy_sweep_zeal") {
    1024
} else {
    64 * 1024
};
const MAX_STEP_MULT: usize = 4;
#[derive(Clone, Debug)]
pub(crate) struct Unswept {
    pages: [VecDeque<u32>; SLAB_CLASSES],
    finish: (usize, usize, bool, usize, usize),
    size: usize,
    freed: usize,
    buf_freed: usize,
    room: usize,
    left: usize,
    live_bytes: usize,
    interval: usize,
}
impl Unswept {
    fn highest_page(&mut self) -> Option<u32> {
        let pages = self.pages.iter_mut();
        pages.max_by_key(|p| p.back().copied())?.pop_back()
    }
    fn has_pages(&self) -> bool {
        self.pages.iter().any(|p| !p.is_empty())
    }
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(super) fn clone_box(&self) -> Box<Self> {
        Box::new(self.clone())
    }
}
impl Heap {
    #[optimize(size)]
    fn finish_lazy_pace(
        &mut self,
        bytes_before: usize,
        buffers_before: usize,
        live: usize,
        unmarked: usize,
        buffers: usize,
        young_died: bool,
    ) {
        self.pace.after_full(
            bytes_before,
            live,
            unmarked,
            buffers_before,
            buffers,
            young_died,
        );
        if bytes_before.saturating_sub(live).saturating_mul(8) >= bytes_before {
            self.pace.clear_compile_backoff();
        }
        self.gc_threshold = self.pace.next_at();
        self.expect_growth();
    }
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn try_begin_sweep(
        &mut self,
        bytes_before: usize,
        buffers_before: usize,
        young_died: bool,
    ) -> bool {
        let disabled = cfg!(feature = "gc_zeal") && !cfg!(feature = "lazy_sweep_zeal");
        if disabled
            || self.object_count() < MIN_OBJECTS
            || bytes_before < MIN_LIVE_BYTES
            || self.external.has_host_objects()
        {
            return false;
        }
        let marked = self.marks.count();
        let dead = self.object_count().saturating_sub(marked);
        let string_work = self.strings.dynamic.work_to_sweep();
        if 2 * dead + string_work + self.page_class.len() <= MIN_WORK {
            return false;
        }
        let mut pages: [Vec<u32>; SLAB_CLASSES] = Default::default();
        self.reset_active_pages_for_full_sweep();
        self.elements.begin_sweep();
        for (page, &byte) in self.page_class.iter().enumerate().skip(1) {
            if let Some(class) = SlabClass::from_u8(byte) {
                pages[class.index()].push(page as u32);
            }
        }
        // Distinct closures keep young-GC `Arena::sweep` monomorphizations single-caller.
        // Small side arenas sweep eagerly so lazy steps only track slab pages and strings.
        self.symbols.sweep(true, |_| {});
        let non_bigint_live = self.live_bytes().saturating_sub(self.bigints.held_bytes());
        if let Some(spares) = self.bigint_spares.as_deref_mut() {
            spares.begin_sweep(non_bigint_live);
            self.bigints.sweep(true, |big| spares.recycle(big));
        } else {
            self.bigints.sweep(true, |_| {});
        }
        self.upvalues.sweep(true, |_| {});
        let upval_lists = &mut self.upval_lists;
        self.closures.sweep(true, |c| upval_lists.free(c.upvalues));
        let external = &mut self.external;
        self.strings
            .begin_sweep(MIN_STRING_WORK, |t| external.keep_text(&t));
        // Bump epochs and gc_count before JS runs again or any dead id can be reused.
        // Invalidates own_keys, split_cache, for_in hints, and prototype caches at once.
        self.shapes.bump_gc_proto_epochs();
        self.gc_count += 1;
        self.allocs_since_gc = [0; SLAB_CLASSES];
        if !pages.iter().any(|p| !p.is_empty()) && self.strings.unswept.is_none() {
            self.trim(false);
            let (live, unmarked, buffers) = (
                self.live_bytes(),
                self.unmarked_bytes(),
                self.buffer_bytes(),
            );
            self.finish_lazy_pace(
                bytes_before,
                buffers_before,
                live,
                unmarked,
                buffers,
                young_died,
            );
            return true;
        }
        let objects = self.object_count();
        let (size, unmarked, code_bytes, buf_start) = (
            self.live_bytes(),
            self.unmarked_bytes(),
            self.external.bytes(),
            self.buffer_bytes(),
        );
        let owned = size.saturating_sub(unmarked) as u64;
        let est_live = (owned * marked as u64 / objects.max(1) as u64) as usize;
        let rem = self.strings.dynamic.work_to_sweep() * (self.strings.unswept.is_some() as usize);
        let page_count: usize = pages.iter().map(Vec::len).sum();
        let unswept = Unswept {
            pages: pages.map(VecDeque::from),
            finish: (
                bytes_before,
                buffers_before,
                young_died,
                code_bytes,
                buf_start,
            ),
            size,
            freed: 0,
            buf_freed: 0,
            room: (est_live / 7 * 3 / 2).max(MIN_INTERVAL),
            left: 2 * objects.saturating_sub(marked) + rem + page_count,
            live_bytes: size,
            interval: MIN_INTERVAL,
        };
        self.plan_sweep(Box::new(unswept));
        true
    }
    pub(crate) fn sweep_step(&mut self) {
        let unswept = self.unswept.as_ref();
        let Some(u) = unswept else { return };
        let live = self.live_bytes();
        let grown = live.saturating_sub(u.live_bytes);
        let alloc = (live + self.swept_bytes(u)).saturating_sub(u.size);
        let mut steps = (grown / u.interval).max(1);
        if u.room > 0 && alloc >= u.room {
            steps = steps.max(2);
        }
        self.sweep_pieces(steps.min(MAX_STEP_MULT).saturating_mul(SWEEP_STEP));
    }
    pub(crate) fn complete_sweep(&mut self) {
        if self.unswept.is_some() {
            self.sweep_pieces(usize::MAX);
        }
    }
    #[optimize(size)]
    pub(crate) fn sweep_pieces(&mut self, budget: usize) {
        let taken = self.unswept.take();
        let Some(mut unswept) = taken else { return };
        let mut spent = 0;
        if unswept.has_pages() {
            let (before, before_buf) = (self.live_bytes(), self.buffer_bytes());
            while spent < budget {
                let page = unswept.highest_page();
                let Some(page) = page else { break };
                let swept = self.sweep_lazy_page(page);
                spent += 1 + swept.cells + swept.freed;
            }
            unswept.freed += before.saturating_sub(self.live_bytes());
            unswept.buf_freed += before_buf.saturating_sub(self.buffer_bytes());
        }
        if self.strings.unswept.is_some() && (spent < budget || !unswept.has_pages()) {
            let (string_spent, freed) = self.strings.sweep_some(budget.saturating_sub(spent));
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
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(super) fn sweep_for_page(&mut self, class: SlabClass) -> bool {
        self.sweep_until(
            |_, u| u.pages[class.index()].pop_front(),
            |_, swept| swept.cells > 0,
        )
    }
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(super) fn sweep_for_buffer(&mut self, size: usize) {
        self.sweep_until(
            |_, u| u.highest_page(),
            |heap, _| heap.has_free_buffer(size),
        );
    }
    // Sweeps one zero-mark unswept page from any class so cross-class reuse works during
    // lazy sweep without growing the cell table or sweeping non-empty pages early.
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(super) fn sweep_empty_unswept_page(&mut self) {
        self.sweep_until(
            |heap, u| {
                u.pages.iter_mut().find_map(|queue| {
                    let pos = queue.iter().position(|&p| heap.page_has_no_marks(p))?;
                    queue.remove(pos)
                })
            },
            |heap, _| !heap.pages.empty.is_empty(),
        );
    }
    #[optimize(size)]
    fn sweep_until(
        &mut self,
        mut next: impl FnMut(&Self, &mut Unswept) -> Option<u32>,
        mut done: impl FnMut(&Self, Swept) -> bool,
    ) -> bool {
        let taken = self.unswept.take();
        let Some(mut unswept) = taken else {
            return false;
        };
        let (before, before_buf) = (self.live_bytes(), self.buffer_bytes());
        let mut found = false;
        while let Some(page) = next(self, &mut unswept) {
            let swept = self.sweep_lazy_page(page);
            unswept.left = unswept.left.saturating_sub(1 + swept.cells + swept.freed);
            if done(self, swept) {
                found = true;
                break;
            }
        }
        let freed = before.saturating_sub(self.live_bytes());
        unswept.freed += freed;
        unswept.buf_freed += before_buf.saturating_sub(self.buffer_bytes());
        unswept.live_bytes = unswept.live_bytes.saturating_sub(freed);
        self.gc_threshold = self.gc_threshold.saturating_sub(freed);
        if self.sweep_done(&unswept) {
            self.gc_threshold = 0;
        }
        self.unswept = Some(unswept);
        found
    }
    fn sweep_done(&self, u: &Unswept) -> bool {
        let strings = self.strings.unswept.as_ref();
        let done = strings.is_none_or(|s| s.words.is_empty());
        !u.has_pages() && done
    }
    fn swept_bytes(&self, u: &Unswept) -> usize {
        u.freed + self.strings.unswept.as_ref().map_or(0, |s| s.bytes_swept)
    }
    #[optimize(size)]
    fn plan_sweep(&mut self, mut unswept: Box<Unswept>) {
        let live = self.live_bytes();
        let alloc = (live + self.swept_bytes(&unswept)).saturating_sub(unswept.size);
        let room = unswept.room.saturating_sub(alloc) as u64;
        let left = unswept.left.max(SWEEP_STEP) as u64;
        unswept.interval = ((room * SWEEP_STEP as u64 / left) as usize).max(MIN_INTERVAL);
        unswept.live_bytes = live;
        self.gc_threshold = live + unswept.interval;
        self.expect_growth();
        self.unswept = Some(unswept);
    }
    #[optimize(size)]
    fn end_sweep(&mut self, unswept: &Unswept) {
        debug_assert!(self.strings.unswept.is_none());
        let live = unswept.size.saturating_sub(self.swept_bytes(unswept));
        self.trim(false);
        let (bytes_before, buffers_before, young_died, code_bytes, buf_start) = unswept.finish;
        let buffers = buf_start.saturating_sub(unswept.buf_freed);
        let unmarked = code_bytes.saturating_add(buffers);
        self.finish_lazy_pace(
            bytes_before,
            buffers_before,
            live,
            unmarked,
            buffers,
            young_died,
        );
    }
    pub(super) fn is_condemned(&self, id: ObjectId) -> bool {
        let unswept = self.unswept.as_ref();
        let Some(u) = unswept else { return false };
        if self.marks.contains(id.raw()) {
            return false;
        }
        let page = id.raw() >> PAGE_SHIFT;
        let byte = self.page_class.get(page as usize).copied();
        let class = byte.and_then(SlabClass::from_u8);
        class.is_some_and(|c| {
            let (front, back) = u.pages[c.index()].as_slices();
            let index = branchless_lower_bound(front, page, |&p| p);
            if front.get(index) == Some(&page) {
                return true;
            }
            index == front.len() && {
                let back_index = branchless_lower_bound(back, page, |&p| p);
                back.get(back_index) == Some(&page)
            }
        })
    }
}

#[cfg(all(test, feature = "lazy_sweep_zeal"))]
mod zeal_tests {
    use super::*;
    use crate::heap::{ObjHeader, ObjectKind};
    use crate::host::NoopHostHooks;

    #[test]
    fn lazy_sweep_zeal_starts_unfinished_sweep_on_tiny_heap() {
        let mut heap = Heap::new();
        for _ in 0..8 {
            heap.alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
            heap.alloc_latin1(b"zeal_tiny_string_0123456789");
        }
        crate::gc::collect_due(&mut heap, &[], &mut NoopHostHooks);
        assert!(heap.unswept.is_some());
        assert!(heap.strings.unswept.is_some());
        heap.complete_sweep();
        assert!(heap.unswept.is_none());
        assert!(heap.miscounted().is_empty());
    }
}
