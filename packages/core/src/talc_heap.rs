// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Talc-backed heap for the Wasm global allocator, with a single memory.grow hook.
// Large blocks at the heap end extend and truncate flush so small allocations cannot pin them.
use std::alloc::Layout;
use std::ptr::{null_mut, NonNull};
use talc::{OomHandler, Span, Talc};
pub(crate) const WASM_PAGE: usize = 65_536;
const LARGE_MIN: usize = 1 << 20;
const MIN_PORTION: usize = 512 * 1024;
const MAX_PORTION: usize = 4 * 1024 * 1024;
const WORD_SIZE: usize = core::mem::size_of::<usize>();
const TAG_SIZE: usize = WORD_SIZE;
const MIN_CHUNK_SIZE: usize = 3 * WORD_SIZE;
const INIT_META: usize = 2 * TAG_SIZE + 2 * (usize::BITS as usize) * WORD_SIZE;
const TOP_MIN: usize = 4 * 1024 * 1024;
const GAP_MIN: usize = 512 * 1024;
const GAP_MAX: usize = 12 * 1024 * 1024;
static PROMOTIONS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static SLIDES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static SLIDE_BYTES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static FALLBACKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static FALLBACK_MAX: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
fn note_promotion() {
    PROMOTIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}
fn note_slide(bytes: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    SLIDES.fetch_add(1, Relaxed);
    SLIDE_BYTES.fetch_add(bytes, Relaxed);
}
fn note_fallback(size: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    FALLBACKS.fetch_add(1, Relaxed);
    FALLBACK_MAX.fetch_max(size, Relaxed);
}
pub(crate) fn memory_stats() -> (usize, usize, usize, usize, usize) {
    use std::sync::atomic::Ordering::Relaxed;
    (
        PROMOTIONS.load(Relaxed),
        SLIDES.load(Relaxed),
        SLIDE_BYTES.load(Relaxed),
        FALLBACKS.load(Relaxed),
        FALLBACK_MAX.load(Relaxed),
    )
}
fn gap_target(size: usize) -> usize {
    (size / 4).clamp(GAP_MIN, GAP_MAX)
}
fn gap_low(size: usize) -> usize {
    (size / 8).clamp(GAP_MIN, GAP_MAX)
}
fn is_top_candidate(old_layout: Layout, new_size: usize) -> bool {
    old_layout.size() >= LARGE_MIN && new_size >= TOP_MIN && new_size > old_layout.size()
}
#[derive(Clone, Copy)]
struct TopBlock {
    base: *mut u8,
    size: usize,
    end: *mut u8,
    align: usize,
    at_end: bool,
    gap_touched: bool,
}
impl TopBlock {
    const EMPTY: Self = Self {
        base: null_mut(),
        size: 0,
        end: null_mut(),
        align: 0,
        at_end: false,
        gap_touched: false,
    };
}
pub(crate) trait PageSource {
    fn end_addr(&self) -> usize;
    fn total_bytes(&self) -> usize;
    // SAFETY: growing returns the previous memory end, or null on failure, without moving it.
    // `pages` must fit the source's remaining capacity.
    unsafe fn grow(&mut self, pages: usize) -> *mut u8;
}
fn align_up_by(addr: usize, align: usize) -> Option<usize> {
    if align == 0 || !align.is_power_of_two() {
        return None;
    }
    let mask = align - 1;
    addr.checked_add(mask).map(|value| value & !mask)
}
fn align_up_word(addr: usize) -> Option<usize> {
    align_up_by(addr, WORD_SIZE)
}
fn pages_for(bytes: usize) -> Option<(usize, usize)> {
    if bytes > isize::MAX as usize {
        return None;
    }
    let pages = bytes.checked_add(WASM_PAGE - 1)? / WASM_PAGE;
    let total = pages.checked_mul(WASM_PAGE)?;
    Some((pages, total))
}
struct HeapOom<P>(P, Span, *mut u8, bool, TopBlock);
impl<P> HeapOom<P> {
    const fn new(pages: P) -> Self {
        Self(pages, Span::empty(), null_mut(), false, TopBlock::EMPTY)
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
        if mem_end != self.0.end_addr() {
            return Err(());
        }
        let need = target.checked_sub(mem_end).ok_or(())?;
        let Some((pages, total)) = pages_for(need) else {
            return Err(());
        };
        // SAFETY: the page source grows past its current end and returns that old end.
        // `pages_for` bounds the request and a failed grow leaves memory unchanged.
        let base = unsafe { self.0.grow(pages) };
        if base.is_null() || base as usize != mem_end {
            return Err(());
        }
        let mut total = total;
        if (base as usize).wrapping_add(total) == 0 {
            total -= WORD_SIZE;
        }
        self.2 = base.wrapping_add(total);
        if target > self.2 as usize {
            return Err(());
        }
        Ok(())
    }
    // SAFETY: `target_acme` and `min_acme` are at or above the current heap acme.
    // The page source only grows past `mem_end` and returns the new end on success.
    unsafe fn grow_mem_to(&mut self, target_acme: usize, min_acme: usize) -> Result<*mut u8, ()> {
        let old_acme_ptr = self.1.get_base_acme().ok_or(())?.1;
        let old_acme = old_acme_ptr as usize;
        let mem_end = self.2 as usize;
        let mut chosen = target_acme;
        while chosen > mem_end {
            if mem_end != self.0.end_addr() {
                return Err(());
            }
            let need = chosen.checked_sub(mem_end).ok_or(())?;
            let Some((pages, total)) = pages_for(need) else {
                if chosen > min_acme {
                    chosen = min_acme;
                    continue;
                }
                return Err(());
            };
            // SAFETY: the page source grows past its current end and returns that old end.
            // `pages_for` bounds the request and a failed grow leaves memory unchanged.
            let base = unsafe { self.0.grow(pages) };
            if base.is_null() {
                if chosen > min_acme {
                    chosen = min_acme;
                    continue;
                }
                return Err(());
            }
            if base as usize != mem_end {
                return Err(());
            }
            let mut total = total;
            if (base as usize).wrapping_add(total) == 0 {
                total -= WORD_SIZE;
            }
            self.2 = base.wrapping_add(total);
            if chosen > self.2 as usize {
                return Err(());
            }
            return Ok(old_acme_ptr.wrapping_add(chosen - old_acme));
        }
        Ok(old_acme_ptr.wrapping_add(chosen - old_acme))
    }
    fn first_heap(talc: &mut Talc<Self>, layout: Layout) -> Result<(), ()> {
        let (size, align) = (layout.size(), layout.align());
        let need = INIT_META
            .checked_add(align)
            .and_then(|value| value.checked_add(size))
            .and_then(|value| value.checked_add(TAG_SIZE))
            .and_then(|value| value.checked_add(MIN_CHUNK_SIZE))
            .ok_or(())?;
        let (pages, total) = pages_for(need).ok_or(())?;
        let (claimed, mem_end, large) = {
            // SAFETY: this is the first heap, so the page source grows from its current end.
            // The span is the fresh region, aligned and large enough for talc's metadata.
            unsafe {
                let base = talc.oom_handler.0.grow(pages);
                if base.is_null() {
                    return Err(());
                }
                let mut bytes = total;
                if (base as usize).wrapping_add(bytes) == 0 {
                    bytes -= WORD_SIZE;
                }
                let mem_end = base.wrapping_add(bytes);
                let base_addr = base as usize;
                let alloc_base =
                    align_up_by(base_addr.checked_add(INIT_META).ok_or(())?, align).ok_or(())?;
                let req_end = align_up_word(alloc_base.checked_add(size).ok_or(())?)
                    .ok_or(())?
                    .checked_add(TAG_SIZE)
                    .ok_or(())?;
                let large = size >= LARGE_MIN;
                let initial_acme = if large { req_end } else { mem_end as usize };
                if initial_acme > mem_end as usize {
                    return Err(());
                }
                let acme_ptr = if large {
                    base.wrapping_add(initial_acme - base_addr)
                } else {
                    mem_end
                };
                let claimed = talc.claim(Span::new(base, acme_ptr))?;
                (claimed, mem_end, large)
            }
        };
        let oom = &mut talc.oom_handler;
        oom.1 = claimed;
        oom.2 = mem_end;
        if !oom.4.base.is_null() {
            oom.4.at_end = false;
        }
        if large {
            oom.3 = true;
        }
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
                let req_end = align_up_word(alloc_base.checked_add(size).ok_or(())?)
                    .ok_or(())?
                    .checked_add(TAG_SIZE)
                    .ok_or(())?;
                let min_extra = size.max(MIN_CHUNK_SIZE - TAG_SIZE);
                let exact_end = req_end
                    .max(
                        alloc_end
                            .checked_add(min_extra)
                            .and_then(|value| value.checked_add(TAG_SIZE))
                            .ok_or(())?,
                    )
                    .max(old_acme.checked_add(MIN_CHUNK_SIZE).ok_or(())?);
                let large = size >= LARGE_MIN;
                let target_acme = if large {
                    exact_end
                } else if talc.oom_handler.3 {
                    let extra =
                        (talc.oom_handler.0.total_bytes() / 8).clamp(MIN_PORTION, MAX_PORTION);
                    old_acme
                        .checked_add(extra)
                        .map_or(exact_end, |value| exact_end.max(value))
                } else {
                    let offset = exact_end.checked_sub(base_addr).ok_or(())?;
                    let rounded = offset
                        .div_ceil(WASM_PAGE)
                        .checked_mul(WASM_PAGE)
                        .ok_or(())?;
                    base_addr.checked_add(rounded).ok_or(())?
                };
                (exact_end, target_acme, large)
            }
        };
        let top = talc.oom_handler.4;
        if !top.base.is_null() && top.at_end {
            let top_base = top.base as usize;
            if exact_end > top_base {
                return Self::claim_above_top(talc, layout);
            }
            let target_acme = target_acme.min(top_base);
            let new_acme = talc.oom_handler.ptr_at(target_acme);
            // SAFETY: the heap is live and `new_acme` stays inside the free gap below the top.
            // Extending up to `top_base` does not overlap the top block's allocation.
            let next_heap = unsafe { talc.extend(heap, Span::new(base, new_acme)) };
            let (_, next_acme) = next_heap.get_base_acme().ok_or(())?;
            if (next_acme as usize) <= old_acme {
                return Err(());
            }
            let oom = &mut talc.oom_handler;
            oom.1 = next_heap;
            oom.4.gap_touched = true;
            if large {
                oom.3 = true;
            }
            return Ok(());
        }
        // SAFETY: `heap` is this allocator's live span, the allocator is idle in its OOM
        // handler, and the new span extends it within memory owned by the page source.
        let next_heap = unsafe {
            let new_acme = talc.oom_handler.grow_mem_to(target_acme, exact_end)?;
            let next_heap = talc.extend(heap, Span::new(base, new_acme));
            let (_, next_acme) = next_heap.get_base_acme().ok_or(())?;
            if (next_acme as usize) <= old_acme {
                return Err(());
            }
            next_heap
        };
        let oom = &mut talc.oom_handler;
        oom.1 = next_heap;
        if large {
            oom.3 = true;
        }
        Ok(())
    }
    fn claim_above_top(talc: &mut Talc<Self>, layout: Layout) -> Result<(), ()> {
        note_fallback(layout.size());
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
        let hi_base = align_up_word(top.end as usize).ok_or(())?;
        let (size, align) = (layout.size(), layout.align());
        let large = size >= LARGE_MIN;
        let alloc_base = align_up_by(hi_base.checked_add(TAG_SIZE).ok_or(())?, align).ok_or(())?;
        let req_end = align_up_word(alloc_base.checked_add(size).ok_or(())?)
            .ok_or(())?
            .checked_add(TAG_SIZE)
            .ok_or(())?;
        let min_end = req_end.max(
            hi_base
                .checked_add(TAG_SIZE)
                .and_then(|value| value.checked_add(MIN_CHUNK_SIZE))
                .ok_or(())?,
        );
        let extra = (talc.oom_handler.0.total_bytes() / 8).clamp(MIN_PORTION, MAX_PORTION);
        let target = if large {
            min_end
        } else {
            min_end.max(hi_base.checked_add(extra).ok_or(())?)
        };
        // SAFETY: `target` is above the current memory end and within the page source.
        // Growing linear memory does not move or overwrite any live allocation.
        let grown = unsafe { talc.oom_handler.grow_raw_mem_to(target) };
        let chosen = if grown.is_ok() {
            target
        } else {
            // SAFETY: `min_end` is the minimum needed for the new secondary span.
            // A failed grow leaves memory unchanged and reports the error.
            if unsafe { talc.oom_handler.grow_raw_mem_to(min_end) }.is_err() {
                return Err(());
            }
            min_end
        };
        let hi_start = talc.oom_handler.ptr_at(hi_base);
        let hi_end = talc.oom_handler.ptr_at(chosen);
        // SAFETY: the new span lies above `top.end` and within memory grown by the page source.
        // Claiming it registers a secondary talc span without touching the top block.
        let hi_span = unsafe { talc.claim(Span::new(hi_start, hi_end))? };
        let oom = &mut talc.oom_handler;
        oom.1 = hi_span;
        oom.4.at_end = false;
        oom.4.gap_touched = false;
        if large {
            oom.3 = true;
        }
        Ok(())
    }
}
impl<P: PageSource> OomHandler for HeapOom<P> {
    fn handle_oom(talc: &mut Talc<Self>, layout: Layout) -> Result<(), ()> {
        if layout.size() > isize::MAX as usize {
            return Err(());
        }
        if talc.oom_handler.1.is_empty() {
            return Self::first_heap(talc, layout);
        }
        Self::extend_heap(talc, layout)
    }
}
pub(crate) struct TalcHeap<P: PageSource>(Talc<HeapOom<P>>);
impl<P: PageSource> TalcHeap<P> {
    pub(crate) const fn new(pages: P) -> Self {
        Self(Talc::new(HeapOom::new(pages)))
    }
    // SAFETY: `layout` has a nonzero size and the caller upholds `GlobalAlloc::alloc`.
    // The returned pointer is live for `layout` and must be freed with the same layout.
    pub(crate) unsafe fn alloc(&mut self, layout: Layout, zeroed: bool) -> *mut u8 {
        if layout.size() > isize::MAX as usize {
            return null_mut();
        }
        // SAFETY: `layout` is valid and talc owns all blocks it hands out.
        // Zeroing covers only the freshly allocated block returned by talc.
        unsafe {
            let Ok(ptr) = self.0.malloc(layout) else {
                return null_mut();
            };
            if zeroed {
                ptr.as_ptr().write_bytes(0, layout.size());
            }
            ptr.as_ptr()
        }
    }
    // SAFETY: `ptr` came from `alloc` or `realloc` with `layout` and is still live.
    // It must be freed exactly once with the same layout.
    pub(crate) unsafe fn dealloc(&mut self, ptr: *mut u8, layout: Layout) {
        let Some(nn) = NonNull::new(ptr) else {
            return;
        };
        let top = self.0.oom_handler.4;
        if !top.base.is_null() && ptr == top.base {
            debug_assert_eq!(top.size, layout.size());
            // SAFETY: `ptr` is the top block's base and is live with `layout`.
            // Releasing the top block leaves its memory available to the heap.
            unsafe {
                self.dealloc_top();
            }
            return;
        }
        if ptr as usize == wind::heap::cell_table_hint() {
            wind::heap::clear_cell_table_hint();
        }
        // SAFETY: the layout matches the allocation talc handed out for this pointer.
        // The block is live and no other reference is handed to talc before this free.
        unsafe {
            self.0.free(nn, layout);
        }
    }
    // SAFETY: the top block is live and its allocation is being freed.
    // The top block is cleared before its region is returned to talc.
    unsafe fn dealloc_top(&mut self) {
        wind::heap::clear_cell_table_hint();
        let top = core::mem::replace(&mut self.0.oom_handler.4, TopBlock::EMPTY);
        if !top.at_end {
            // SAFETY: the top block is live and disjoint from the secondary talc span.
            // Claiming it registers the freed region back in talc's free lists.
            let _ = unsafe { self.0.claim(Span::new(top.base, top.end)) };
        }
    }
    fn is_last_in_heap(&self, ptr: *mut u8, size: usize) -> bool {
        let heap = self.0.oom_handler.1;
        if heap.is_empty() {
            return false;
        }
        let Some(min_acme) = (ptr as usize)
            .checked_add(size)
            .and_then(align_up_word)
            .and_then(|value| value.checked_add(TAG_SIZE))
        else {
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
            let alloc_end = match span.get_base_acme() {
                Some((_, alloc_end)) => alloc_end,
                None => {
                    let min_end = base.wrapping_add(MIN_CHUNK_SIZE + TAG_SIZE);
                    if (min_end as usize) >= (old_acme as usize) {
                        return;
                    }
                    min_end
                }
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
        let Some(need) = (ptr as usize)
            .checked_add(new_size)
            .and_then(align_up_word)
            .and_then(|value| value.checked_add(TAG_SIZE))
        else {
            return false;
        };
        let heap = self.0.oom_handler.1;
        let Some((base, old_acme)) = heap.get_base_acme() else {
            return false;
        };
        let Some(exact_end) = (old_acme as usize)
            .checked_add(MIN_CHUNK_SIZE)
            .map(|min_end| need.max(min_end))
        else {
            return false;
        };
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
                self.0.oom_handler.4.gap_touched = true;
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
        if !self.0.oom_handler.4.base.is_null() && ptr == self.0.oom_handler.4.base {
            // SAFETY: `ptr` is the top block's base and is live with `old_layout`.
            // The top block realloc path preserves its bytes and returns the new pointer.
            return unsafe { self.realloc_top(ptr, old_layout, new_size) };
        }
        if self.0.oom_handler.4.base.is_null()
            && is_top_candidate(old_layout, new_size)
            && ptr as usize == wind::heap::cell_table_hint()
        {
            // SAFETY: `ptr` is live with `old_layout` and `new_size` is larger.
            // Promotion copies the block before freeing it back to talc on success.
            let promoted = unsafe { self.promote_top(ptr, nn, old_layout, new_size) };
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
            if self.0.grow_in_place(nn, old_layout, new_size).is_ok() {
                return ptr;
            }
            if self.is_last_in_heap(ptr, old_layout.size())
                && self.extend_for_in_place(ptr, old_layout, new_size)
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
        let mem_end = self.0.oom_handler.2 as usize;
        let align = old_layout.align().max(WORD_SIZE);
        let min_gap = gap_target(new_size);
        let ideal_base = mem_end.saturating_sub(new_size) & !(align - 1);
        let (new_base, new_end) = if ideal_base >= heap_acme.saturating_add(min_gap) {
            (ideal_base, ideal_base + new_size)
        } else {
            let mut gap = min_gap;
            loop {
                let Some(base) = align_up_by(heap_acme.saturating_add(gap), align) else {
                    return null_mut();
                };
                let Some(end) = base.checked_add(new_size) else {
                    return null_mut();
                };
                // SAFETY: `end` is above the current memory end and within the page source.
                // Growing linear memory leaves the old block live for the copy below.
                if unsafe { self.0.oom_handler.grow_raw_mem_to(end) }.is_ok() {
                    break (base, end);
                }
                if gap == 0 {
                    return null_mut();
                }
                gap = 0;
            }
        };
        let dst = self.0.oom_handler.ptr_at(new_base);
        // SAFETY: `ptr` is live for `old_layout.size()` bytes and `dst` lies above the
        // truncated talc heap, so the source and destination do not overlap.
        unsafe { std::ptr::copy_nonoverlapping(ptr, dst, old_layout.size()) };
        note_promotion();
        // SAFETY: `ptr` is live with `old_layout` and its bytes were copied to `dst`.
        // Freeing and truncating returns the old block to talc before recording the top.
        unsafe {
            self.0.free(nn, old_layout);
            self.truncate_tail();
        }
        let end = self.0.oom_handler.ptr_at(new_end);
        self.0.oom_handler.4 = TopBlock {
            base: dst,
            size: new_size,
            end,
            align: old_layout.align(),
            at_end: true,
            gap_touched: false,
        };
        dst
    }
    // SAFETY: `ptr` is the live top block base with `old_layout`; `new_size` is valid.
    // The returned pointer is live for `new_size` and the old pointer is no longer valid.
    unsafe fn realloc_top(&mut self, ptr: *mut u8, old_layout: Layout, new_size: usize) -> *mut u8 {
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
            unsafe { self.grow_top_fallback(old_layout, new_size) }
        }
    }
    // SAFETY: `ptr` is the live top block base and `new_size` is smaller than its size.
    // The returned pointer is live for `new_size`; the old pointer is stale if it moved.
    unsafe fn shrink_top(&mut self, ptr: *mut u8, new_size: usize) -> *mut u8 {
        let top = self.0.oom_handler.4;
        if !top.at_end {
            let mut next = top;
            next.size = new_size;
            self.0.oom_handler.4 = next;
            return ptr;
        }
        let align = top.align.max(WORD_SIZE);
        let mem_end = self.0.oom_handler.2 as usize;
        let ideal_base = mem_end.saturating_sub(new_size) & !(align - 1);
        if ideal_base >= (top.base as usize).saturating_add(WASM_PAGE) {
            let dst = self.0.oom_handler.ptr_at(ideal_base);
            // SAFETY: `dst` is above `top.base` and `new_size` is smaller than the old size,
            // so `ptr::copy` moves the live bytes safely even when the ranges overlap.
            unsafe { std::ptr::copy(top.base, dst, new_size) };
            note_slide(new_size);
            let end = self.0.oom_handler.ptr_at(ideal_base + new_size);
            self.0.oom_handler.4 = TopBlock {
                base: dst,
                size: new_size,
                end,
                align: top.align,
                at_end: true,
                gap_touched: false,
            };
            return dst;
        }
        let end = self.0.oom_handler.ptr_at((top.base as usize) + new_size);
        let mut next = top;
        next.size = new_size;
        next.end = end;
        self.0.oom_handler.4 = next;
        ptr
    }
    // SAFETY: the top block is at the memory end and `new_size` is larger than `old_layout.size()`.
    // On success the block's bytes are copied if it slides; on failure nothing changes.
    unsafe fn grow_top_at_end(&mut self, old_layout: Layout, new_size: usize) -> *mut u8 {
        let top = self.0.oom_handler.4;
        let Some((_, heap_acme)) = self.0.oom_handler.1.get_base_acme() else {
            return null_mut();
        };
        let heap_acme = heap_acme as usize;
        let align = top.align.max(WORD_SIZE);
        let gap = (top.base as usize).saturating_sub(heap_acme);
        let slide = if top.gap_touched && gap < gap_low(new_size) {
            let target = gap_target(new_size);
            align_up_by(target.saturating_sub(gap), align).unwrap_or(0)
        } else {
            0
        };
        let base_addr = top.base as usize;
        let Some(with_slide) = base_addr
            .checked_add(slide)
            .and_then(|value| value.checked_add(new_size))
        else {
            return null_mut();
        };
        let mut chosen_slide = slide;
        // SAFETY: `with_slide` is at or above the current memory end.
        // Growing linear memory leaves the live top block unchanged for the copy below.
        if unsafe { self.0.oom_handler.grow_raw_mem_to(with_slide) }.is_err() {
            if chosen_slide == 0 {
                return null_mut();
            }
            chosen_slide = 0;
            let Some(without_slide) = base_addr.checked_add(new_size) else {
                return null_mut();
            };
            // SAFETY: `without_slide` is above the old block end and within the page source.
            // Growing linear memory leaves the live top block unchanged.
            if unsafe { self.0.oom_handler.grow_raw_mem_to(without_slide) }.is_err() {
                return null_mut();
            }
        }
        let new_base_addr = base_addr + chosen_slide;
        let dst = if chosen_slide > 0 {
            let dst = self.0.oom_handler.ptr_at(new_base_addr);
            // SAFETY: `dst` is above `top.base` and `old_layout.size()` bytes are live;
            // `ptr::copy` handles an overlapping upward slide safely.
            unsafe { std::ptr::copy(top.base, dst, old_layout.size()) };
            note_slide(old_layout.size());
            dst
        } else {
            top.base
        };
        let end = self.0.oom_handler.ptr_at(new_base_addr + new_size);
        self.0.oom_handler.4 = TopBlock {
            base: dst,
            size: new_size,
            end,
            align: top.align,
            at_end: true,
            gap_touched: if chosen_slide > 0 {
                false
            } else {
                top.gap_touched
            },
        };
        dst
    }
    // SAFETY: the top block is live below a secondary span and `new_size` is larger.
    // On success the block's bytes are copied before the old region returns to talc.
    unsafe fn grow_top_fallback(&mut self, old_layout: Layout, new_size: usize) -> *mut u8 {
        let old_top = self.0.oom_handler.4;
        // SAFETY: the secondary span is live and its top allocations may have been freed.
        // Truncating its tail lets the moved table reuse that freed memory in place.
        unsafe { self.truncate_tail() };
        let Some((_, hi_acme)) = self.0.oom_handler.1.get_base_acme() else {
            return null_mut();
        };
        let align = old_layout.align().max(WORD_SIZE);
        let Some(new_base) = align_up_by(hi_acme as usize, align) else {
            return null_mut();
        };
        let Some(new_end) = new_base.checked_add(new_size) else {
            return null_mut();
        };
        // SAFETY: `new_end` is above the secondary span and current memory end.
        // Growing linear memory leaves the old top block live for the copy below.
        if unsafe { self.0.oom_handler.grow_raw_mem_to(new_end) }.is_err() {
            return null_mut();
        }
        let dst = self.0.oom_handler.ptr_at(new_base);
        // SAFETY: `old_top.base` is live for `old_layout.size()` bytes and `dst` lies above
        // the secondary span, so the source and destination do not overlap.
        unsafe { std::ptr::copy_nonoverlapping(old_top.base, dst, old_layout.size()) };
        note_slide(old_layout.size());
        // SAFETY: the old top block is live and disjoint from all talc spans.
        // Claiming it returns the freed region to talc's free lists.
        let _ = unsafe { self.0.claim(Span::new(old_top.base, old_top.end)) };
        let end = self.0.oom_handler.ptr_at(new_end);
        self.0.oom_handler.4 = TopBlock {
            base: dst,
            size: new_size,
            end,
            align: old_layout.align(),
            at_end: true,
            gap_touched: false,
        };
        dst
    }
}
#[cfg(test)]
#[path = "talc_heap_tests.rs"]
mod tests;
