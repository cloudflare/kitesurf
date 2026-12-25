// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Talc-backed heap for the Wasm global allocator, with a single memory.grow hook.
// Large blocks at the heap end extend and truncate flush so small allocations cannot pin them.
use std::alloc::Layout;
use std::ptr::{null_mut, NonNull};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use talc::{OomHandler, Span, Talc};
pub(crate) const WASM_PAGE: usize = 65_536;
const LARGE_MIN: usize = 1 << 20;
const MIN_PORTION: usize = 128 * 1024;
const MAX_PORTION: usize = 4 * 1024 * 1024;
const WORD_SIZE: usize = core::mem::size_of::<usize>();
const TAG_SIZE: usize = WORD_SIZE;
const MIN_CHUNK_SIZE: usize = 3 * WORD_SIZE;
const INIT_META: usize = 2 * TAG_SIZE + 2 * (usize::BITS as usize) * WORD_SIZE;
// Guard covers talc 4.4.3 boundary tags and free-chunk list links; the zero proof depends on
// this version, so re-check talc's claim/extend/malloc writes when raising the dependency.
const ZERO_GUARD: usize = 64;
const TOP_OLD_MIN: usize = 128 * 1024;
const TOP_MIN: usize = 256 * 1024;
const GAP_MIN: usize = 256 * 1024;
const GAP_LOW_MIN: usize = 128 * 1024;
const GAP_LOW_MAX: usize = 2 * 1024 * 1024;
const GAP_MAX: usize = 6 * 1024 * 1024;
const UNPIN_MAX_TOP: usize = 12 * 1024 * 1024;
const UNPIN_MAX_HI: usize = 8 * 1024 * 1024;
static PROMOTIONS: AtomicUsize = AtomicUsize::new(0);
static SLIDES: AtomicUsize = AtomicUsize::new(0);
static SLIDE_BYTES: AtomicUsize = AtomicUsize::new(0);
static FALLBACKS: AtomicUsize = AtomicUsize::new(0);
static FALLBACK_MAX: AtomicUsize = AtomicUsize::new(0);
fn note_slide(bytes: usize) {
    SLIDES.fetch_add(1, Relaxed);
    SLIDE_BYTES.fetch_add(bytes, Relaxed);
}
#[rustfmt::skip]
pub(crate) fn memory_stats() -> (usize, usize, usize, usize, usize) {
    (PROMOTIONS.load(Relaxed), SLIDES.load(Relaxed), SLIDE_BYTES.load(Relaxed),
     FALLBACKS.load(Relaxed), FALLBACK_MAX.load(Relaxed))
}
fn gap_low(size: usize) -> usize {
    (size / 16).clamp(GAP_LOW_MIN, GAP_LOW_MAX)
}
fn gap_target(size: usize) -> usize {
    (size / 8).clamp(GAP_MIN, GAP_MAX)
}
fn soft_reserve(size: usize) -> usize {
    (gap_target(size) / 2).min(512 * 1024)
}
fn is_top_candidate(old_layout: Layout, new_size: usize) -> bool {
    old_layout.size() >= TOP_OLD_MIN && new_size >= TOP_MIN && new_size > old_layout.size()
}
#[derive(Clone, Copy)]
struct TopBlock {
    base: *mut u8,
    size: usize,
    end: *mut u8,
    align: usize,
    at_end: bool,
    low_heap: Span,
}
impl TopBlock {
    #[rustfmt::skip]
    const EMPTY: Self = Self {
        base: null_mut(), size: 0, end: null_mut(), align: 0, at_end: false,
        low_heap: Span::empty(),
    };
}
pub(crate) trait PageSource {
    fn end_addr(&self) -> usize;
    fn total_bytes(&self) -> usize;
    // SAFETY: growing returns the previous memory end, or null on failure, without moving it.
    // `pages` must fit the source's remaining capacity.
    unsafe fn grow(&mut self, pages: usize) -> *mut u8;
    fn grown_zeroed(&self) -> bool {
        cfg!(target_arch = "wasm32")
    }
}
fn align_up_by(addr: usize, align: usize) -> Option<usize> {
    let mask = align.checked_sub(1).filter(|&mask| align & mask == 0)?;
    addr.checked_add(mask).map(|value| value & !mask)
}
fn block_end(addr: usize, size: usize) -> Option<usize> {
    align_up_by(addr.checked_add(size)?, WORD_SIZE)?.checked_add(TAG_SIZE)
}
fn pages_for(bytes: usize) -> Option<(usize, usize)> {
    (bytes <= isize::MAX as usize).then_some(())?;
    let pages = bytes.checked_add(WASM_PAGE - 1)? / WASM_PAGE;
    Some((pages, pages.checked_mul(WASM_PAGE)?))
}
// Field 6 (`fresh_from`) is the pre-grow memory end of the last growth inside `alloc`.
// Nothing except talc's own tags may be written above `fresh_from` before `alloc` returns.
struct HeapOom<P>(P, Span, *mut u8, bool, TopBlock, bool, usize);
impl<P> HeapOom<P> {
    #[rustfmt::skip]
    const fn new(pages: P) -> Self {
        Self(pages, Span::empty(), null_mut(), false, TopBlock::EMPTY, false, 0)
    }
}
impl<P: PageSource> HeapOom<P> {
    fn ptr_at(&self, addr: usize) -> *mut u8 {
        self.2.wrapping_sub((self.2 as usize) - addr)
    }
    // SAFETY: `target` must be at or above the current memory end and within the page source.
    // Growing only extends linear memory and leaves live allocations untouched.
    unsafe fn grow_raw_mem_to(&mut self, target: usize) -> Result<(), ()> {
        let mem_end = self.2 as usize;
        if target <= mem_end {
            return Ok(());
        }
        (mem_end == self.0.end_addr()).then_some(()).ok_or(())?;
        let (pages, mut total) = pages_for(target - mem_end).ok_or(())?;
        // SAFETY: the page source grows past its current end and returns that old end.
        // `pages_for` bounds the request and a failed grow leaves memory unchanged.
        let base = unsafe { self.0.grow(pages) };
        (!base.is_null() && base as usize == mem_end)
            .then_some(())
            .ok_or(())?;
        total -= WORD_SIZE * ((base as usize).wrapping_add(total) == 0) as usize;
        self.6 = mem_end;
        self.2 = base.wrapping_add(total);
        (target <= self.2 as usize).then_some(()).ok_or(())
    }
    // SAFETY: `target_acme` and `min_acme` are at or above the current heap acme.
    // The page source only grows past `mem_end` and returns the new end on success.
    unsafe fn grow_mem_to(&mut self, target_acme: usize, min_acme: usize) -> Result<*mut u8, ()> {
        let old_acme_ptr = self.1.get_base_acme().ok_or(())?.1;
        let old_acme = old_acme_ptr as usize;
        // SAFETY: `target_acme` and `min_acme` lie at or above the current heap acme.
        // Falling back to `min_acme` retries a smaller grow without mutating live blocks.
        let chosen = if unsafe { self.grow_raw_mem_to(target_acme) }.is_ok() {
            target_acme
        } else if min_acme < target_acme
            && self.2 as usize == self.0.end_addr()
            && unsafe { self.grow_raw_mem_to(min_acme) }.is_ok()
        {
            min_acme
        } else {
            return Err(());
        };
        Ok(old_acme_ptr.wrapping_add(chosen - old_acme))
    }
    fn first_heap(talc: &mut Talc<Self>, layout: Layout) -> Result<(), ()> {
        let (size, align) = (layout.size(), layout.align());
        let extra = align.checked_add(size + TAG_SIZE + MIN_CHUNK_SIZE);
        let need = INIT_META.checked_add(extra.ok_or(())?).ok_or(())?;
        let (pages, total) = pages_for(need).ok_or(())?;
        let (claimed, mem_end, large) = {
            // SAFETY: this is the first heap, so the page source grows from its current end.
            // The span is the fresh region, aligned and large enough for talc's metadata.
            unsafe {
                let base = talc.oom_handler.0.grow(pages);
                let base = (!base.is_null()).then_some(base).ok_or(())?;
                let mut bytes = total;
                bytes -= WORD_SIZE * ((base as usize).wrapping_add(bytes) == 0) as usize;
                let mem_end = base.wrapping_add(bytes);
                let base_addr = base as usize;
                let alloc_base =
                    align_up_by(base_addr.checked_add(INIT_META).ok_or(())?, align).ok_or(())?;
                let req_end = block_end(alloc_base, size).ok_or(())?;
                let large = size >= LARGE_MIN;
                let initial_acme = if large { req_end } else { mem_end as usize };
                (initial_acme <= mem_end as usize).then_some(()).ok_or(())?;
                let acme_ptr = base.wrapping_add(initial_acme - base_addr);
                let claimed = talc.claim(Span::new(base, acme_ptr))?;
                (claimed, mem_end, large)
            }
        };
        let oom = &mut talc.oom_handler;
        oom.1 = claimed;
        oom.2 = mem_end;
        #[cfg(target_arch = "wasm32")]
        wind::heap::set_zeroed_bytes_alloc(crate::swap_alloc::try_alloc_zeroed_vec);
        oom.4.at_end = oom.4.at_end && oom.4.base.is_null();
        oom.3 |= large;
        Ok(())
    }
    fn extend_heap(talc: &mut Talc<Self>, layout: Layout) -> Result<(), ()> {
        let heap = talc.oom_handler.1;
        let (base, old_acme_ptr) = heap.get_base_acme().ok_or(())?;
        let old_acme = old_acme_ptr as usize;
        let base_addr = base as usize;
        let (exact_end, target_acme, large) = {
            // SAFETY: `heap` is this allocator's live span, the allocator is idle in its OOM
            // handler, and reading its allocated span does not mutate any tag or free list.
            unsafe {
                let alloc_span = talc.get_allocated_span(heap);
                let alloc_end = alloc_span
                    .get_base_acme()
                    .map_or(base_addr.checked_add(TAG_SIZE).ok_or(())?, |(_, end)| {
                        end as usize
                    });
                let (size, align) = (layout.size(), layout.align());
                let alloc_base = align_up_by(alloc_end, align).ok_or(())?;
                let req_end = block_end(alloc_base, size).ok_or(())?;
                let min_extra = size.max(MIN_CHUNK_SIZE - TAG_SIZE);
                let exact_end = req_end
                    .max(alloc_end.checked_add(min_extra + TAG_SIZE).ok_or(())?)
                    .max(old_acme.checked_add(MIN_CHUNK_SIZE).ok_or(())?);
                let large = size >= LARGE_MIN;
                let target_acme = if large {
                    exact_end
                } else if talc.oom_handler.3 {
                    let extra =
                        (talc.oom_handler.0.total_bytes() / 16).clamp(MIN_PORTION, MAX_PORTION);
                    old_acme.saturating_add(extra).max(exact_end)
                } else {
                    let offset = exact_end.checked_sub(base_addr).ok_or(())?;
                    base_addr
                        .checked_add(offset.div_ceil(WASM_PAGE) * WASM_PAGE)
                        .ok_or(())?
                };
                (exact_end, target_acme, large)
            }
        };
        let top = talc.oom_handler.4;
        let next_heap = if !top.base.is_null() && top.at_end {
            let top_base = top.base as usize;
            if exact_end > top_base {
                return Self::claim_above_top(talc, layout);
            }
            let soft_limit = top_base.saturating_sub(soft_reserve(top.size));
            let limit = if exact_end <= soft_limit {
                soft_limit
            } else {
                wind::heap::note_low_gap();
                top_base
            };
            let target_acme = target_acme.min(limit);
            let new_acme = talc.oom_handler.ptr_at(target_acme);
            // SAFETY: the heap is live and `new_acme` stays inside the free gap below the top.
            // Extending up to `top_base` does not overlap the top block's allocation.
            let next_heap = unsafe { talc.extend(heap, Span::new(base, new_acme)) };
            let (_, next_acme) = next_heap.get_base_acme().ok_or(())?;
            if (next_acme as usize) <= old_acme {
                return Err(());
            }
            next_heap
        } else {
            // SAFETY: `heap` is this allocator's live span, the allocator is idle in its OOM
            // handler, and the new span extends it within memory owned by the page source.
            unsafe {
                let new_acme = talc.oom_handler.grow_mem_to(target_acme, exact_end)?;
                let next_heap = talc.extend(heap, Span::new(base, new_acme));
                let (_, next_acme) = next_heap.get_base_acme().ok_or(())?;
                if (next_acme as usize) <= old_acme {
                    return Err(());
                }
                next_heap
            }
        };
        let oom = &mut talc.oom_handler;
        oom.1 = next_heap;
        if !top.base.is_null() && !top.at_end && !large {
            wind::heap::note_low_gap();
        }
        oom.3 |= large;
        Ok(())
    }
    fn claim_above_top(talc: &mut Talc<Self>, layout: Layout) -> Result<(), ()> {
        FALLBACKS.fetch_add(1, Relaxed);
        FALLBACK_MAX.fetch_max(layout.size(), Relaxed);
        let heap = talc.oom_handler.1;
        let (base, old_acme_ptr) = heap.get_base_acme().ok_or(())?;
        let old_acme = old_acme_ptr as usize;
        let top = talc.oom_handler.4;
        let top_base = top.base as usize;
        if top_base >= old_acme.saturating_add(MIN_CHUNK_SIZE) {
            let new_acme = talc.oom_handler.ptr_at(top_base);
            // SAFETY: the gap below the top block is free memory owned by this allocator.
            // Extending the heap up to `top_base` keeps that gap in talc's free lists.
            let next_heap = unsafe { talc.extend(heap, Span::new(base, new_acme)) };
            talc.oom_handler.1 = next_heap;
        }
        let hi_base = align_up_by(top.end as usize, WORD_SIZE).ok_or(())?;
        let (size, align) = (layout.size(), layout.align());
        let large = size >= LARGE_MIN;
        let alloc_base = align_up_by(hi_base.checked_add(TAG_SIZE).ok_or(())?, align).ok_or(())?;
        let req_end = block_end(alloc_base, size).ok_or(())?;
        let min_end = req_end.max(hi_base.checked_add(TAG_SIZE + MIN_CHUNK_SIZE).ok_or(())?);
        let min_portion = hi_base.checked_add(MIN_PORTION).ok_or(())?;
        let target = min_end.max(if large { 0 } else { min_portion });
        // SAFETY: `target` is above the current memory end and within the page source.
        // Growing linear memory does not move or overwrite any live allocation.
        let grown = unsafe { talc.oom_handler.grow_raw_mem_to(target) };
        // SAFETY: `min_end` is the minimum needed for the new secondary span.
        // A failed grow leaves memory unchanged and reports the error.
        let chosen = if grown.is_ok() {
            target
        } else if unsafe { talc.oom_handler.grow_raw_mem_to(min_end) }.is_ok() {
            min_end
        } else {
            return Err(());
        };
        let hi_start = talc.oom_handler.ptr_at(hi_base);
        let hi_end = talc.oom_handler.ptr_at(chosen);
        // SAFETY: the new span lies above `top.end` and within memory grown by the page source.
        // Claiming it registers a secondary talc span without touching the top block.
        let hi_span = unsafe { talc.claim(Span::new(hi_start, hi_end))? };
        let low_heap = talc.oom_handler.1;
        let oom = &mut talc.oom_handler;
        oom.4.low_heap = low_heap;
        oom.1 = hi_span;
        oom.4.at_end = false;
        oom.3 |= large;
        if !large {
            wind::heap::note_low_gap();
        }
        Ok(())
    }
}
impl<P: PageSource> OomHandler for HeapOom<P> {
    fn handle_oom(talc: &mut Talc<Self>, layout: Layout) -> Result<(), ()> {
        talc.oom_handler.6 = 0;
        if talc.oom_handler.5 || layout.size() > isize::MAX as usize {
            return Err(());
        }
        if talc.oom_handler.1.is_empty() {
            return Self::first_heap(talc, layout);
        }
        Self::extend_heap(talc, layout)
    }
}
// SAFETY: `ptr` is live for `size` bytes; bytes at `>= fresh` outside `ZERO_GUARD`
// came from the last zeroed grow untouched except by talc's boundary tags.
#[rustfmt::skip]
unsafe fn zero_allocated(ptr: *mut u8, size: usize, fresh: usize, zero_pages: bool) -> usize {
    let (start, end) = (ptr as usize, ptr as usize + size);
    let clean_start = fresh.max(start).saturating_add(ZERO_GUARD);
    let clean_end = end.saturating_sub(ZERO_GUARD);
    // SAFETY: every write stays in `start..end`, leaving only virgin zeroed pages;
    // the debug/test slice reads the same `size` initialized bytes to verify zeros.
    unsafe {
        let skipped = if zero_pages && fresh != 0 && clean_start < clean_end {
            ptr.write_bytes(0, clean_start - start);
            ptr.add(clean_end - start).write_bytes(0, end - clean_end);
            clean_end - clean_start
        } else {
            ptr.write_bytes(0, size);
            0
        };
        #[cfg(any(test, debug_assertions))]
        assert!(core::slice::from_raw_parts(ptr, size).iter().all(|&b| b == 0));
        skipped
    }
}
pub(crate) struct TalcHeap<P: PageSource>(Talc<HeapOom<P>>, #[cfg(test)] usize);
impl<P: PageSource> TalcHeap<P> {
    #[rustfmt::skip]
    pub(crate) const fn new(pages: P) -> Self {
        Self(Talc::new(HeapOom::new(pages)), #[cfg(test)] 0)
    }
    // SAFETY: `layout` has a nonzero size and the caller upholds `GlobalAlloc::alloc`.
    // The returned pointer is live for `layout` and must be freed with the same layout.
    #[rustfmt::skip]
    pub(crate) unsafe fn alloc(&mut self, layout: Layout, zeroed: bool) -> *mut u8 {
        if layout.size() > isize::MAX as usize { return null_mut(); }
        self.0.oom_handler.6 = 0;
        // SAFETY: `layout` is valid and talc owns all blocks it hands out.
        // Zeroing covers only the freshly allocated block returned by talc.
        unsafe {
            let Ok(ptr) = self.0.malloc(layout) else { return null_mut(); };
            if zeroed {
                let (f, z) = (self.0.oom_handler.6, self.0.oom_handler.0.grown_zeroed());
                let s = zero_allocated(ptr.as_ptr(), layout.size(), f, z);
                #[cfg(test)] { self.1 += s; }
                let _ = s;
            }
            ptr.as_ptr()
        }
    }
    // SAFETY: `oom.1` is a secondary talc span above `top.end` with no metadata bins.
    // Empty spans are removed; non-empty spans have any freed bottom trimmed for `top`.
    unsafe fn try_reclaim_hi_span(&mut self) -> bool {
        let hi_span = self.0.oom_handler.1;
        let Some((hi_base, hi_acme)) = hi_span.get_base_acme() else {
            return false;
        };
        // SAFETY: `hi_span` is a live span from `claim`/`extend`; reading mutates nothing.
        // Its allocated span bounds all live blocks currently above the top block.
        let alloc_span = unsafe { self.0.get_allocated_span(hi_span) };
        if alloc_span.is_empty() {
            // SAFETY: `hi_span` holds no live blocks and no metadata bins.
            // Truncating to empty removes its free chunk from talc's bins.
            let _ = unsafe { self.0.truncate(hi_span, Span::empty()) };
            let oom = &mut self.0.oom_handler;
            oom.1 = oom.4.low_heap;
            oom.4.low_heap = Span::empty();
            oom.4.at_end = true;
            return true;
        }
        if let Some(live_base) = alloc_span
            .get_base_acme()
            .map(|(base, _)| base)
            .filter(|&b| (b as usize) >= (hi_base as usize).saturating_add(WASM_PAGE))
        {
            // SAFETY: `live_base..hi_acme` contains every live block in `hi_span`.
            // Trimming the free bottom lets `top` extend in place into that window.
            let trimmed = unsafe { self.0.truncate(hi_span, Span::new(live_base, hi_acme)) };
            self.0.oom_handler.1 = trimmed;
        }
        false
    }
    // SAFETY: `bytes` is nonzero and probing with `probe_no_oom` leaves the heap unchanged.
    // The probe block is freed immediately, so no allocation outlives this call.
    unsafe fn can_alloc_below(&mut self, bytes: usize) -> bool {
        let Ok(layout) = Layout::from_size_align(bytes, WORD_SIZE) else {
            return false;
        };
        self.0.oom_handler.5 = true;
        // SAFETY: `layout` is valid and talc owns the heap; the OOM handler is disabled.
        // A failed probe returns Err without allocating or mutating live blocks.
        let probe = unsafe { self.0.malloc(layout) };
        self.0.oom_handler.5 = false;
        let Ok(ptr) = probe else {
            return false;
        };
        // SAFETY: `ptr` was just returned by talc with `layout` and is not used again.
        // Freeing it returns the probe block to talc's bins before the real allocation.
        unsafe { self.0.free(ptr, layout) };
        true
    }
    // SAFETY: `ptr` was just freed into talc and may have been in the secondary span.
    // Reclaiming an empty or trimmed secondary span restores the top block to the heap end.
    #[cold]
    #[inline(never)]
    unsafe fn reclaim_after_free(&mut self, ptr: *mut u8) {
        let top_base = self.0.oom_handler.4.base;
        if !top_base.is_null() && (ptr as usize) >= (self.0.oom_handler.4.end as usize) {
            // SAFETY: freeing a block in the secondary span above `top.end` may empty it.
            // Trimming or reclaiming restores the top block before new allocations land.
            unsafe { self.try_reclaim_hi_span() };
        }
    }
    // SAFETY: `ptr` came from `alloc` or `realloc` with `layout` and is still live.
    // It must be freed exactly once with the same layout.
    pub(crate) unsafe fn dealloc(&mut self, ptr: *mut u8, layout: Layout) {
        let Some(nn) = NonNull::new(ptr) else {
            return;
        };
        if ptr == self.0.oom_handler.4.base {
            debug_assert_eq!(self.0.oom_handler.4.size, layout.size());
            // SAFETY: `ptr` is the top block's base and is live with `layout`.
            // Releasing the top block leaves its memory available to the heap.
            unsafe { self.dealloc_top() };
            return;
        }
        if ptr as usize == wind::heap::cell_table_hint() {
            wind::heap::clear_cell_table_hint();
        }
        // SAFETY: the layout matches the allocation talc handed out for this pointer.
        // The block is live and no other reference is handed to talc before this free.
        unsafe { self.0.free(nn, layout) };
        if !self.0.oom_handler.4.at_end {
            // SAFETY: `ptr` was just freed; the secondary span may now be empty or trimmed.
            // Reclaiming restores the top block to the memory end immediately.
            unsafe { self.reclaim_after_free(ptr) };
        }
    }
    // SAFETY: `base..end` is freed top memory adjacent to `low` or free in talc.
    // Extending `low` or claiming the span returns the whole region to talc once.
    unsafe fn return_top_region(&mut self, base: *mut u8, end: *mut u8, low: Span) {
        let low_base = low
            .get_base_acme()
            .filter(|&(_, acme)| std::ptr::eq(acme, base))
            .map(|(base, _)| base);
        if let Some(low_base) = low_base {
            // SAFETY: `low` ends at `base`, and `end` covers the freed top and trimmed window.
            // Extending it keeps the gap and old table as one contiguous talc free piece.
            let _ = unsafe { self.0.extend(low, Span::new(low_base, end)) };
        } else {
            // SAFETY: the region is live top memory disjoint from every other talc span.
            // Claiming it returns the freed region to talc's free lists.
            let _ = unsafe { self.0.claim(Span::new(base, end)) };
        }
    }
    // SAFETY: the top block is live and its allocation is being freed.
    // The top block is cleared before its region is returned to talc.
    unsafe fn dealloc_top(&mut self) {
        wind::heap::clear_cell_table_hint();
        let top = core::mem::replace(&mut self.0.oom_handler.4, TopBlock::EMPTY);
        if !top.at_end {
            let heap = self.0.oom_handler.1;
            let hi_base = heap.get_base_acme().map_or(top.end, |(base, _)| base);
            // SAFETY: the top block is freed and the window up to the secondary span is free.
            // Returning it keeps the gap and old table contiguous in talc's free lists.
            unsafe { self.return_top_region(top.base, hi_base, top.low_heap) };
        }
    }
    fn is_last_in_heap(&self, ptr: *mut u8, size: usize) -> bool {
        let heap = self.0.oom_handler.1;
        if heap.is_empty() {
            return false;
        }
        let Some(min_acme) = block_end(ptr as usize, size) else {
            return false;
        };
        // SAFETY: `heap` is the span returned by this allocator's claim or extend.
        // Reading its allocated span does not mutate any tag or free list.
        let span = unsafe { self.0.get_allocated_span(heap) };
        let Some((_, alloc_end)) = span.get_base_acme() else {
            return false;
        };
        let alloc_end = alloc_end as usize;
        alloc_end >= min_acme && alloc_end - min_acme < MIN_CHUNK_SIZE
    }
    // SAFETY: the heap has a live span whose tail was just shrunk in place.
    // Truncating to its allocated span keeps every live allocation inside the heap.
    unsafe fn truncate_tail(&mut self) {
        let heap = self.0.oom_handler.1;
        let Some((base, old_acme)) = heap.get_base_acme() else {
            return;
        };
        // SAFETY: the allocated span is contained in the live heap span.
        // Truncating keeps every live allocation and leaves `mem_end` unchanged.
        unsafe {
            let span = self.0.get_allocated_span(heap);
            let min_end = base.wrapping_add(MIN_CHUNK_SIZE + TAG_SIZE);
            let alloc_end = match span.get_base_acme() {
                Some((_, alloc_end)) => alloc_end,
                None if (min_end as usize) < (old_acme as usize) => min_end,
                None => return,
            };
            if (alloc_end as usize) < (old_acme as usize) {
                let next = self.0.truncate(heap, Span::new(base, alloc_end));
                self.0.oom_handler.1 = next;
            }
        }
    }
    // SAFETY: `ptr` is the last live allocation and `layout` describes its current size.
    // `new_size` is larger than `layout.size()` and within `isize::MAX`.
    unsafe fn extend_for_in_place(
        &mut self,
        ptr: *mut u8,
        layout: Layout,
        new_size: usize,
    ) -> bool {
        let Some(need) = block_end(ptr as usize, new_size) else {
            return false;
        };
        let heap = self.0.oom_handler.1;
        let Some((base, old_acme)) = heap.get_base_acme() else {
            return false;
        };
        let exact_end = need.max((old_acme as usize).saturating_add(MIN_CHUNK_SIZE));
        let Some(nn) = NonNull::new(ptr) else {
            return false;
        };
        let top = self.0.oom_handler.4;
        if !top.base.is_null() && top.at_end {
            if exact_end > top.base as usize {
                return false;
            }
            let new_acme = self.0.oom_handler.ptr_at(exact_end);
            // SAFETY: the heap is live and `exact_end` stays below the top block base.
            // Extending the span keeps the block in place so grow_in_place can use the space.
            unsafe {
                let next_heap = self.0.extend(heap, Span::new(base, new_acme));
                self.0.oom_handler.1 = next_heap;
                return self.0.grow_in_place(nn, layout, new_size).is_ok();
            }
        }
        // SAFETY: the heap is live, `exact_end` is past its acme, and `ptr` is the last block.
        // Extending to its new tag lets grow_in_place preserve the block's bytes.
        unsafe {
            let Ok(new_acme) = self.0.oom_handler.grow_mem_to(exact_end, exact_end) else {
                return false;
            };
            let next_heap = self.0.extend(heap, Span::new(base, new_acme));
            self.0.oom_handler.1 = next_heap;
            self.0.grow_in_place(nn, layout, new_size).is_ok()
        }
    }
    // SAFETY: `ptr` is live with `old_layout` and `new_size` is larger.
    // Promotion succeeds only when `ptr` is the hinted cell table and a top candidate.
    #[cold]
    #[inline(never)]
    unsafe fn promote_if_candidate(
        &mut self,
        ptr: *mut u8,
        nn: NonNull<u8>,
        old_layout: Layout,
        new_size: usize,
    ) -> *mut u8 {
        if !is_top_candidate(old_layout, new_size) || ptr as usize != wind::heap::cell_table_hint()
        {
            return null_mut();
        }
        // SAFETY: `ptr` is live with `old_layout` and `new_size` is larger.
        // Promotion copies the block before freeing it back to talc on success.
        unsafe { self.promote_top(ptr, nn, old_layout, new_size) }
    }
    // SAFETY: `ptr` came from `alloc` or `realloc` with `old_layout`.
    // `new_size` is the requested size and the caller upholds `GlobalAlloc::realloc`.
    pub(crate) unsafe fn realloc(
        &mut self,
        ptr: *mut u8,
        old_layout: Layout,
        new_size: usize,
    ) -> *mut u8 {
        if new_size > isize::MAX as usize {
            return null_mut();
        }
        let Some(nn) = NonNull::new(ptr) else {
            return null_mut();
        };
        let top_base = self.0.oom_handler.4.base;
        if ptr == top_base {
            // SAFETY: `ptr` is the top block's base and is live with `old_layout`.
            // The top block realloc path preserves its bytes and returns the new pointer.
            return unsafe { self.realloc_top(ptr, old_layout, new_size) };
        }
        if top_base.is_null() {
            // SAFETY: `ptr` is live with `old_layout` and `new_size` is larger.
            // The helper promotes only a hinted top candidate and leaves other blocks alone.
            let promoted = unsafe { self.promote_if_candidate(ptr, nn, old_layout, new_size) };
            if !promoted.is_null() {
                return promoted;
            }
        }
        if new_size == old_layout.size() {
            return ptr;
        }
        if new_size < old_layout.size() {
            let was_last = self.is_last_in_heap(ptr, old_layout.size());
            // SAFETY: the block was allocated with `old_layout` and `new_size`
            // is smaller, so shrinking keeps the pointer and truncates its tail.
            unsafe {
                self.0.shrink(nn, old_layout, new_size);
                if was_last {
                    self.truncate_tail();
                }
            }
            return ptr;
        }
        // SAFETY: `ptr` is live with `old_layout` and `new_size` is larger; growing either
        // succeeds in place, extends at the heap end, or moves without freeing on failure.
        unsafe {
            if self.0.grow_in_place(nn, old_layout, new_size).is_ok()
                || (self.is_last_in_heap(ptr, old_layout.size())
                    && self.extend_for_in_place(ptr, old_layout, new_size))
            {
                return ptr;
            }
            self.move_realloc(ptr, nn, old_layout, new_size)
        }
    }
    // SAFETY: `ptr` is live with `old_layout` and `new_size` is larger.
    // The new block copies `old_layout.size()` bytes before freeing `ptr`.
    unsafe fn move_realloc(
        &mut self,
        ptr: *mut u8,
        nn: NonNull<u8>,
        old_layout: Layout,
        new_size: usize,
    ) -> *mut u8 {
        let Ok(layout) = Layout::from_size_align(new_size, old_layout.align()) else {
            return null_mut();
        };
        // SAFETY: `layout` is a valid nonzero layout and talc owns the heap.
        // On success the old block is copied before it is freed back to talc.
        let dst = unsafe {
            let Ok(dst) = self.0.malloc(layout) else {
                return null_mut();
            };
            std::ptr::copy_nonoverlapping(ptr, dst.as_ptr(), old_layout.size());
            self.0.free(nn, old_layout);
            dst
        };
        dst.as_ptr()
    }
    // SAFETY: `floor` lies above every live talc span; growing linear memory leaves all
    // existing allocations intact and returns `(base, end)` for the moved top block.
    unsafe fn reserve_top_above(
        &mut self,
        floor: usize,
        align: usize,
        new_size: usize,
        mut gap: usize,
    ) -> Option<(usize, usize)> {
        loop {
            let base = align_up_by(floor.saturating_add(gap), align)?;
            let end = base.checked_add(new_size)?;
            // SAFETY: `end` is above the current memory end and within the page source.
            // Growing linear memory leaves existing live blocks untouched for the copy.
            if unsafe { self.0.oom_handler.grow_raw_mem_to(end) }.is_ok() {
                return Some((base, end));
            }
            if gap == 0 {
                return None;
            }
            gap = 0;
        }
    }
    // SAFETY: `ptr` is live with `old_layout` and `new_size` is larger than its size.
    // On success the block is copied before `ptr` is freed; on failure nothing changes.
    unsafe fn promote_top(
        &mut self,
        ptr: *mut u8,
        nn: NonNull<u8>,
        old_layout: Layout,
        new_size: usize,
    ) -> *mut u8 {
        if self.0.oom_handler.1.is_empty() {
            return null_mut();
        }
        // SAFETY: the main heap span is live and its free tail is above all live blocks.
        // Truncating the tail lets the promoted table reuse that already-mapped memory.
        unsafe { self.truncate_tail() };
        let Some((_, heap_acme)) = self.0.oom_handler.1.get_base_acme() else {
            return null_mut();
        };
        let heap_acme = heap_acme as usize;
        let align = old_layout.align().max(WORD_SIZE);
        // SAFETY: `heap_acme` is the end of the truncated main heap and `new_size` is valid.
        // Reserving above `heap_acme` leaves the old block live for the copy below.
        let Some((new_base, new_end)) =
            (unsafe { self.reserve_top_above(heap_acme, align, new_size, gap_target(new_size)) })
        else {
            return null_mut();
        };
        let dst = self.0.oom_handler.ptr_at(new_base);
        // SAFETY: `ptr` is live for `old_layout.size()` bytes and `dst` lies above the
        // truncated talc heap, so the source and destination do not overlap.
        unsafe { std::ptr::copy_nonoverlapping(ptr, dst, old_layout.size()) };
        PROMOTIONS.fetch_add(1, Relaxed);
        // SAFETY: `ptr` is live with `old_layout` and its bytes were copied to `dst`.
        // Freeing and truncating returns the old block to talc before recording the top.
        unsafe {
            self.0.free(nn, old_layout);
            self.truncate_tail();
        }
        let end = self.0.oom_handler.ptr_at(new_end);
        let mut next = TopBlock::EMPTY;
        next.base = dst;
        next.size = new_size;
        next.end = end;
        next.align = old_layout.align();
        next.at_end = true;
        self.0.oom_handler.4 = next;
        dst
    }
    // SAFETY: `top` is the live top block and `new_size` is its requested size.
    // `slide` keeps the top at or above its base; growing memory does not move live blocks.
    unsafe fn resize_top(&mut self, old_size: usize, new_size: usize, slide: usize) -> *mut u8 {
        let top = self.0.oom_handler.4;
        let base_addr = top.base as usize;
        let Some(with_slide) = base_addr
            .checked_add(slide)
            .and_then(|value| value.checked_add(new_size))
        else {
            return null_mut();
        };
        let mut chosen = slide;
        // SAFETY: `with_slide` is at or above the current memory end.
        // Growing linear memory leaves the live top block unchanged for the copy below.
        if unsafe { self.0.oom_handler.grow_raw_mem_to(with_slide) }.is_err() {
            if chosen == 0 {
                return null_mut();
            }
            chosen = 0;
            let Some(without) = base_addr.checked_add(new_size) else {
                return null_mut();
            };
            // SAFETY: `without` is above the old block end and within the page source.
            // Growing linear memory leaves the live top block unchanged.
            if unsafe { self.0.oom_handler.grow_raw_mem_to(without) }.is_err() {
                return null_mut();
            }
        }
        let new_base = base_addr + chosen;
        let copied = old_size.min(new_size);
        let dst = if chosen > 0 {
            let dst = self.0.oom_handler.ptr_at(new_base);
            // SAFETY: `dst` is above `top.base` and `copied` bytes are live;
            // `ptr::copy` handles an overlapping upward slide safely.
            unsafe { std::ptr::copy(top.base, dst, copied) };
            note_slide(copied);
            dst
        } else {
            top.base
        };
        let end = self.0.oom_handler.ptr_at(new_base + new_size);
        let mut next = top;
        next.base = dst;
        next.size = new_size;
        next.end = end;
        next.low_heap = Span::empty();
        self.0.oom_handler.4 = next;
        dst
    }
    // SAFETY: `ptr` is the live top block and `new_size` is its requested size.
    // The room request names an arena growth that must fit below the top block.
    unsafe fn ensure_room_below(
        &mut self,
        ptr: *mut u8,
        old_layout: Layout,
        new_size: usize,
        req_ptr: usize,
        req_old: usize,
        req_new: usize,
    ) -> *mut u8 {
        // SAFETY: `oom.1` is the live secondary span above the top block.
        // Reclaiming or trimming it is safe while the top block stays in place.
        let low_gap = req_ptr == 0 && req_old == 0 && req_new == 1;
        if !self.0.oom_handler.4.at_end && !unsafe { self.try_reclaim_hi_span() } {
            let hi = self.0.oom_handler.1.get_base_acme();
            let hi_small = hi.is_some_and(|(b, e)| (e as usize) - (b as usize) <= UNPIN_MAX_HI);
            let unpin = low_gap && hi_small && old_layout.size() <= UNPIN_MAX_TOP;
            if unpin || new_size > old_layout.size() {
                // SAFETY: the top block is live below a non-empty secondary span.
                // Moving it above the span restores `at_end` and avoids a larger move later.
                return unsafe { self.grow_top_fallback(old_layout, new_size, unpin) };
            }
            if new_size < old_layout.size() {
                self.0.oom_handler.4.size = new_size;
            }
            return ptr;
        }
        // SAFETY: the main heap span is live and its free tail is above all live blocks.
        // Truncating the tail turns freed memory below the top block into usable gap.
        unsafe { self.truncate_tail() };
        let top = self.0.oom_handler.4;
        let Some((_, heap_acme)) = self.0.oom_handler.1.get_base_acme() else {
            return null_mut();
        };
        let heap_acme = heap_acme as usize;
        let gap = (top.base as usize).saturating_sub(heap_acme);
        let slide = if low_gap {
            if gap < soft_reserve(new_size) {
                align_up_by(
                    gap_target(new_size).saturating_sub(gap),
                    top.align.max(WORD_SIZE),
                )
                .unwrap_or(0)
            } else {
                0
            }
        } else {
            let last =
                req_ptr != 0 && req_old > 0 && self.is_last_in_heap(req_ptr as *mut u8, req_old);
            // SAFETY: `req_new` is nonzero and the probe frees its block immediately.
            // Probing does not grow memory or move the top block while `probe_no_oom` is set.
            let reserve = req_new.saturating_add(256 * 1024);
            let need = if last {
                req_new.saturating_sub(req_old).saturating_add(256 * 1024)
            } else if gap >= reserve || unsafe { self.can_alloc_below(req_new) } {
                0
            } else {
                reserve
            };
            if need == 0 || gap >= need {
                0
            } else {
                let floor = if last { req_new / 2 } else { 0 };
                let extra = (new_size / 8).max(floor).clamp(512 * 1024, 4 * 1024 * 1024);
                align_up_by(
                    need.saturating_add(extra).saturating_sub(gap),
                    top.align.max(WORD_SIZE),
                )
                .unwrap_or(0)
            }
        };
        // SAFETY: `ptr` is the live top block and `new_size` is its requested size.
        // `slide` only moves the top upward within memory the page source can grow.
        unsafe { self.resize_top(old_layout.size(), new_size, slide) }
    }
    // SAFETY: `ptr` is the live top block base with `old_layout`; `new_size` is valid.
    // The returned pointer is live for `new_size` and the old pointer is no longer valid.
    unsafe fn realloc_top(&mut self, ptr: *mut u8, old_layout: Layout, new_size: usize) -> *mut u8 {
        let room_req = wind::heap::take_room_request();
        if let Some((req_ptr, req_old, req_new)) = room_req {
            // SAFETY: `ptr` is the live top block and `new_size` is its requested size.
            // The room request names an arena growth that must fit below the top block.
            return unsafe {
                self.ensure_room_below(ptr, old_layout, new_size, req_ptr, req_old, req_new)
            };
        }
        if new_size == old_layout.size() {
            return ptr;
        }
        if new_size < old_layout.size() {
            // SAFETY: `ptr` is the live top block and `new_size` is smaller.
            // Shrinking keeps the block's bytes and updates the top block extent.
            return unsafe { self.shrink_top(ptr, new_size) };
        }
        if self.0.oom_handler.4.at_end {
            // SAFETY: the top block is at the memory end and `new_size` is larger.
            // Growing copies the block only when the gap below it requires a slide.
            unsafe { self.grow_top_at_end(old_layout, new_size) }
        } else {
            // SAFETY: the top block lies below a secondary span and `new_size` is larger.
            // Moving it above that span keeps the table on top of linear memory.
            unsafe { self.grow_top_fallback(old_layout, new_size, false) }
        }
    }
    // SAFETY: `ptr` is the live top block base and `new_size` is smaller than its size.
    // Keeping `top.base` in place leaves mapped pages above `top.end` ready for regrowth.
    unsafe fn shrink_top(&mut self, ptr: *mut u8, new_size: usize) -> *mut u8 {
        let top = self.0.oom_handler.4;
        let mut next = top;
        next.size = new_size;
        if top.at_end {
            next.end = self.0.oom_handler.ptr_at((top.base as usize) + new_size);
        }
        self.0.oom_handler.4 = next;
        ptr
    }
    // SAFETY: the top block is at the memory end and `new_size` is larger than `old_layout.size()`.
    // On success the block's bytes are copied if it slides; on failure nothing changes.
    unsafe fn grow_top_at_end(&mut self, old_layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the main heap span is live and its free tail is above all live blocks.
        // Truncating the tail turns freed memory below the top block into usable gap.
        unsafe { self.truncate_tail() };
        let top = self.0.oom_handler.4;
        let Some((_, heap_acme)) = self.0.oom_handler.1.get_base_acme() else {
            return null_mut();
        };
        let heap_acme = heap_acme as usize;
        let align = top.align.max(WORD_SIZE);
        let gap = (top.base as usize).saturating_sub(heap_acme);
        let slide = if gap < gap_low(new_size) {
            align_up_by(gap_target(new_size).saturating_sub(gap), align).unwrap_or(0)
        } else {
            0
        };
        // SAFETY: the top block is live at the memory end and `new_size` is larger.
        // `slide` only moves the top upward within memory the page source can grow.
        unsafe { self.resize_top(old_layout.size(), new_size, slide) }
    }
    // SAFETY: the top block is live below a secondary span and `new_size` is larger.
    // On success the block's bytes are copied before the old region returns to talc.
    unsafe fn grow_top_fallback(
        &mut self,
        old_layout: Layout,
        new_size: usize,
        force_move: bool,
    ) -> *mut u8 {
        // SAFETY: the secondary span is live and its bottom allocations may have been freed.
        // Trimming or reclaiming it lets the table grow in place again when possible.
        if unsafe { self.try_reclaim_hi_span() } {
            // SAFETY: the top block is at the memory end and `new_size` is larger.
            // Growing copies the block only when the gap below it requires a slide.
            return unsafe { self.grow_top_at_end(old_layout, new_size) };
        }
        let old_top = self.0.oom_handler.4;
        let heap = self.0.oom_handler.1;
        let hi_base = heap.get_base_acme().map(|(base, _)| base as usize);
        let fits = !force_move
            && (old_top.base as usize)
                .checked_add(new_size)
                .zip(hi_base)
                .is_some_and(|(new_end, hi)| new_end <= hi);
        if fits {
            let new_end = (old_top.base as usize) + new_size;
            self.0.oom_handler.4.size = new_size;
            self.0.oom_handler.4.end = self.0.oom_handler.ptr_at(new_end);
            return old_top.base;
        }
        // SAFETY: the secondary span is live and its top allocations may have been freed.
        // Truncating its tail lets the moved table reuse that freed memory in place.
        unsafe { self.truncate_tail() };
        let Some((hi_base, hi_acme)) = self.0.oom_handler.1.get_base_acme() else {
            return null_mut();
        };
        let align = old_layout.align().max(WORD_SIZE);
        // SAFETY: `hi_acme` is the end of the truncated secondary span and `new_size` is valid.
        // Early un-pins keep `gap_target` below `new_base`; late fallbacks add no gap.
        let gap = if force_move { gap_target(new_size) } else { 0 };
        let Some((new_base, new_end)) =
            (unsafe { self.reserve_top_above(hi_acme as usize, align, new_size, gap) })
        else {
            return null_mut();
        };
        let dst = self.0.oom_handler.ptr_at(new_base);
        let copied = old_layout.size().min(new_size);
        // SAFETY: `old_top.base` is live for `old_layout.size()` bytes and `dst` lies above
        // the secondary span, so the source and destination do not overlap.
        unsafe { std::ptr::copy_nonoverlapping(old_top.base, dst, copied) };
        note_slide(copied);
        // SAFETY: the old top and any trimmed window up to `hi_base` are free top memory.
        // Returning them to talc keeps the gap and old table contiguous for reuse.
        unsafe { self.return_top_region(old_top.base, hi_base, old_top.low_heap) };
        let end = self.0.oom_handler.ptr_at(new_end);
        let mut next = old_top;
        next.base = dst;
        next.size = new_size;
        next.end = end;
        next.at_end = true;
        next.low_heap = Span::empty();
        self.0.oom_handler.4 = next;
        dst
    }
}
#[cfg(test)]
#[path = "talc_heap_tests.rs"]
mod tests;
