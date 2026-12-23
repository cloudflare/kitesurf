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
pub(crate) trait PageSource {
    fn end_addr(&self) -> usize;
    fn total_bytes(&self) -> usize;
    // SAFETY: growing returns the previous memory end, or null on failure, without moving it.
    // `pages` must fit the source's remaining capacity.
    unsafe fn grow(&mut self, pages: usize) -> *mut u8;
}
#[derive(Clone, Copy)]
struct Region(*mut u8, usize);
impl Region {
    const EMPTY: Self = Self(null_mut(), 0);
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
struct HeapOom<P>(P, Span, *mut u8, bool);
impl<P> HeapOom<P> {
    const fn new(pages: P) -> Self {
        Self(pages, Span::empty(), null_mut(), false)
    }
}
impl<P: PageSource> HeapOom<P> {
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
        let (next_heap, large) = {
            // SAFETY: `heap` is this allocator's live span, the allocator is idle in its OOM
            // handler, and the new span extends it within memory owned by the page source.
            unsafe {
                let alloc_span = talc.get_allocated_span(heap);
                let (_, alloc_end_ptr) = alloc_span.get_base_acme().ok_or(())?;
                let alloc_end = alloc_end_ptr as usize;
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
                let new_acme = talc.oom_handler.grow_mem_to(target_acme, exact_end)?;
                let next_heap = talc.extend(heap, Span::new(base, new_acme));
                let (_, next_acme) = next_heap.get_base_acme().ok_or(())?;
                if (next_acme as usize) <= old_acme {
                    return Err(());
                }
                (next_heap, large)
            }
        };
        let oom = &mut talc.oom_handler;
        oom.1 = next_heap;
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
pub(crate) struct TalcHeap<P: PageSource>(Talc<HeapOom<P>>, Region);
impl<P: PageSource> TalcHeap<P> {
    pub(crate) const fn new(pages: P) -> Self {
        Self(Talc::new(HeapOom::new(pages)), Region::EMPTY)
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
    // Any oversized capacity is substituted before freeing it back to talc.
    pub(crate) unsafe fn dealloc(&mut self, ptr: *mut u8, layout: Layout) {
        let Some(nn) = NonNull::new(ptr) else {
            return;
        };
        let mut free_layout = layout;
        if !self.1 .0.is_null() && ptr == self.1 .0 {
            free_layout = Layout::from_size_align(self.1 .1, layout.align()).unwrap_or(layout);
            self.1 = Region::EMPTY;
        }
        // SAFETY: the layout matches the allocation talc handed out for this pointer.
        // The block is live and no other reference is handed to talc before this free.
        unsafe {
            self.0.free(nn, free_layout);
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
            let Some((_, alloc_end)) = span.get_base_acme() else {
                return;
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
        let mut talc_layout = old_layout;
        let mut was_oversized = false;
        if !self.1 .0.is_null() && ptr == self.1 .0 {
            if new_size <= self.1 .1 {
                if new_size < old_layout.size() && self.is_last_in_heap(ptr, self.1 .1) {
                    let cap_layout = Layout::from_size_align(self.1 .1, old_layout.align())
                        .unwrap_or(old_layout);
                    // SAFETY: the block was allocated with `cap_layout` and `new_size`
                    // is smaller, so shrinking keeps the pointer and truncates its tail.
                    unsafe {
                        self.0.shrink(nn, cap_layout, new_size);
                        self.truncate_tail();
                    }
                    self.1 = Region::EMPTY;
                }
                return ptr;
            }
            talc_layout =
                Layout::from_size_align(self.1 .1, old_layout.align()).unwrap_or(old_layout);
            was_oversized = true;
        }
        if new_size == talc_layout.size() {
            return ptr;
        }
        if new_size < talc_layout.size() {
            let was_last = self.is_last_in_heap(ptr, talc_layout.size());
            // SAFETY: the block was allocated with `talc_layout` and `new_size`
            // is smaller, so shrinking keeps the pointer and truncates its tail.
            unsafe {
                self.0.shrink(nn, talc_layout, new_size);
                if was_last {
                    self.truncate_tail();
                }
            }
            return ptr;
        }
        // SAFETY: `ptr` is live with `talc_layout` and `new_size` is larger; growing either
        // succeeds in place, extends at the heap end, or moves without freeing on failure.
        unsafe {
            if self.0.grow_in_place(nn, talc_layout, new_size).is_ok() {
                if was_oversized {
                    self.1 = Region::EMPTY;
                }
                return ptr;
            }
            if self.is_last_in_heap(ptr, talc_layout.size())
                && self.extend_for_in_place(ptr, talc_layout, new_size)
            {
                if was_oversized {
                    self.1 = Region::EMPTY;
                }
                return ptr;
            }
            self.move_realloc(ptr, nn, old_layout, talc_layout, new_size, was_oversized)
        }
    }
    // SAFETY: `ptr` is live with `old_layout` and `talc_layout` is its talc size.
    // The new block copies `old_layout.size()` bytes before freeing `ptr`.
    unsafe fn move_realloc(
        &mut self,
        ptr: *mut u8,
        nn: NonNull<u8>,
        old_layout: Layout,
        talc_layout: Layout,
        new_size: usize,
        was_oversized: bool,
    ) -> *mut u8 {
        let large = talc_layout.size() >= LARGE_MIN && (self.1 .0.is_null() || was_oversized);
        if large {
            let reserve = new_size.max(talc_layout.size().saturating_add(talc_layout.size() / 2));
            if reserve > new_size && reserve <= isize::MAX as usize {
                if let Ok(layout) = Layout::from_size_align(reserve, old_layout.align()) {
                    // SAFETY: `layout` is a valid nonzero layout and talc owns the heap.
                    // On success the old block is copied before it is freed back to talc.
                    unsafe {
                        if let Ok(dst) = self.0.malloc(layout) {
                            std::ptr::copy_nonoverlapping(ptr, dst.as_ptr(), old_layout.size());
                            self.0.free(nn, talc_layout);
                            self.1 = Region(dst.as_ptr(), reserve);
                            return dst.as_ptr();
                        }
                    }
                }
            }
        }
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
            self.0.free(nn, talc_layout);
            dst
        };
        if was_oversized {
            self.1 = Region::EMPTY;
        }
        dst.as_ptr()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::small_alloc::{class_of, is_small, Slabs};
    use std::alloc::{GlobalAlloc, System};
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    use std::sync::{Mutex, MutexGuard};
    static TEST_LOCK: Mutex<()> = Mutex::new(());
    static SLAB_HEAP: AtomicUsize = AtomicUsize::new(0);
    struct MockPages(*mut u8, usize, usize, usize);
    impl MockPages {
        const TOTAL_PAGES: usize = 32 * 1024 * 1024 / WASM_PAGE;
        fn new() -> Self {
            let layout = Layout::from_size_align(Self::TOTAL_PAGES * WASM_PAGE, WASM_PAGE).unwrap();
            // SAFETY: the layout is valid and System returns a live aligned buffer or null.
            // The buffer is owned by MockPages and freed with the same layout in Drop.
            let base = unsafe { System.alloc(layout) };
            assert!(!base.is_null());
            Self(base, 0, Self::TOTAL_PAGES, 0)
        }
    }
    impl PageSource for MockPages {
        fn end_addr(&self) -> usize {
            self.0 as usize + self.1 * WASM_PAGE
        }
        fn total_bytes(&self) -> usize {
            self.1 * WASM_PAGE
        }
        // SAFETY: `pages` must fit the remaining mock buffer capacity.
        // The returned pointer is the previous end and remains valid for the grown region.
        unsafe fn grow(&mut self, pages: usize) -> *mut u8 {
            self.3 += 1;
            if self.1 + pages > self.2 {
                return null_mut();
            }
            let old = self.1;
            self.1 += pages;
            self.0.wrapping_add(old * WASM_PAGE)
        }
    }
    impl Drop for MockPages {
        fn drop(&mut self) {
            let layout = Layout::from_size_align(Self::TOTAL_PAGES * WASM_PAGE, WASM_PAGE).unwrap();
            // SAFETY: `base` came from System.alloc with the same layout in `new`.
            // The buffer is no longer referenced once this mock is dropped.
            unsafe {
                System.dealloc(self.0, layout);
            }
        }
    }
    // SAFETY: called only while a TestAlloc holds TEST_LOCK and has published its heap.
    // The heap pointer is valid until TestAlloc::drop clears it before dropping the heap.
    unsafe fn test_alloc_chunk() -> *mut u8 {
        let heap = SLAB_HEAP.load(Relaxed) as *mut TalcHeap<MockPages>;
        // SAFETY: TEST_LOCK keeps the published heap alive and exclusively borrowed.
        // The slab chunk is allocated with the same heap that TestAlloc owns.
        unsafe { (*heap).alloc(crate::small_alloc::chunk_layout(), false) }
    }
    struct TestAlloc {
        slabs: Slabs,
        heap: Box<TalcHeap<MockPages>>,
        _guard: MutexGuard<'static, ()>,
    }
    impl TestAlloc {
        fn new(pages: MockPages) -> Self {
            let guard = TEST_LOCK.lock().unwrap_or_else(|err| err.into_inner());
            let mut heap = Box::new(TalcHeap::new(pages));
            SLAB_HEAP.store(&mut *heap as *mut TalcHeap<MockPages> as usize, Relaxed);
            Self {
                slabs: Slabs::new(),
                heap,
                _guard: guard,
            }
        }
        fn alloc(&mut self, layout: Layout) -> *mut u8 {
            self.alloc_raw(layout, false)
        }
        fn alloc_zeroed(&mut self, layout: Layout) -> *mut u8 {
            self.alloc_raw(layout, true)
        }
        fn alloc_raw(&mut self, layout: Layout, zeroed: bool) -> *mut u8 {
            // SAFETY: single-threaded test allocator and the heap is exclusively borrowed.
            // Zeroing covers only the freshly allocated slot or block.
            unsafe {
                match class_of(layout) {
                    Some(class) => {
                        let slot = self.slabs.alloc_with(class, test_alloc_chunk);
                        if zeroed && !slot.is_null() {
                            slot.write_bytes(0, layout.size());
                        }
                        slot
                    }
                    None => self.heap.alloc(layout, zeroed),
                }
            }
        }
        fn dealloc(&mut self, ptr: *mut u8, layout: Layout) {
            // SAFETY: `ptr` is live with `layout` and came from the matching source.
            // The slabs or heap are exclusively borrowed on this test thread.
            unsafe {
                if is_small(layout) {
                    self.slabs.dealloc(ptr, layout);
                } else {
                    self.heap.dealloc(ptr, layout);
                }
            }
        }
        fn realloc(&mut self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            if new_size > isize::MAX as usize {
                if class_of(layout).is_some() {
                    return null_mut();
                }
                // SAFETY: `ptr` is live with `layout` and the heap rejects the huge size.
                // On failure the old block stays live and the caller keeps ownership.
                return unsafe { self.heap.realloc(ptr, layout, new_size) };
            }
            let Ok(new_layout) = Layout::from_size_align(new_size, layout.align()) else {
                return null_mut();
            };
            match (class_of(layout), class_of(new_layout)) {
                (Some(old), Some(new)) if old == new => ptr,
                (None, None) => {
                    // SAFETY: `ptr` is live with `layout` and both layouts use the heap.
                    // On failure the old block stays live and the caller keeps ownership.
                    unsafe { self.heap.realloc(ptr, layout, new_size) }
                }
                _ => {
                    let moved = self.alloc_raw(new_layout, false);
                    if !moved.is_null() {
                        // SAFETY: `ptr` and `moved` are distinct live blocks of at least the
                        // copied size; the copy runs before the old block is freed.
                        unsafe {
                            std::ptr::copy_nonoverlapping(ptr, moved, layout.size().min(new_size));
                        }
                        self.dealloc(ptr, layout);
                    }
                    moved
                }
            }
        }
    }
    impl Drop for TestAlloc {
        fn drop(&mut self) {
            SLAB_HEAP.store(0, Relaxed);
        }
    }
    fn pattern_word(seed: u64) -> u64 {
        seed.wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(17) ^ 0x5a5a_a5a5_5a5a_a5a5
    }
    fn fill(ptr: *mut u8, len: usize, seed: u64) {
        let (word, full) = (pattern_word(seed), len / 8);
        let bytes = word.to_ne_bytes();
        // SAFETY: `ptr` is a live block of at least `len` bytes from TestAlloc.
        // The writes cover only that block and stay within its length.
        unsafe {
            for i in 0..full {
                (ptr.add(i * 8) as *mut u64).write_unaligned(word);
            }
            for (j, &byte) in bytes.iter().enumerate().take(len % 8) {
                ptr.add(full * 8 + j).write(byte);
            }
        }
    }
    fn check(ptr: *mut u8, len: usize, seed: u64) {
        let (word, full) = (pattern_word(seed), len / 8);
        let bytes = word.to_ne_bytes();
        // SAFETY: `ptr` is a live block of at least `len` bytes from TestAlloc.
        // The reads cover only that block and stay within its length.
        unsafe {
            for i in 0..full {
                let got = (ptr.add(i * 8) as *const u64).read_unaligned();
                assert_eq!(got, word, "word {i}");
            }
            for (j, &byte) in bytes.iter().enumerate().take(len % 8) {
                assert_eq!(ptr.add(full * 8 + j).read(), byte, "tail {j}");
            }
        }
    }
    fn check_zero(ptr: *mut u8, len: usize) {
        // SAFETY: `ptr` is a live block of at least `len` bytes from TestAlloc.
        // Reading the block as a byte slice covers only its allocation.
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
        assert!(bytes.iter().all(|&byte| byte == 0));
    }
    fn assert_flush(alloc: &TestAlloc) {
        // SAFETY: `heap` owns a live talc heap span from claim or extend.
        // Reading its allocated span does not mutate any allocator state.
        let span = unsafe { alloc.heap.0.get_allocated_span(alloc.heap.0.oom_handler.1) };
        let (_, alloc_end) = span.get_base_acme().unwrap();
        let (_, heap_acme) = alloc.heap.0.oom_handler.1.get_base_acme().unwrap();
        assert_eq!(alloc_end, heap_acme);
    }
    fn check_all(live: &[(*mut u8, Layout, u64)]) {
        for &(ptr, l, seed) in live {
            check(ptr, l.size(), seed);
        }
    }
    fn layout(size: usize, align: usize) -> Layout {
        Layout::from_size_align(size, align).unwrap()
    }
    #[test]
    fn small_size_with_large_alignment_routes_to_talc() {
        let mut alloc = TestAlloc::new(MockPages::new());
        let big_align = layout(64, 512);
        let mut ptr = alloc.alloc(big_align);
        assert!(!ptr.is_null() && (ptr as usize).is_multiple_of(512));
        fill(ptr, 64, 11);
        let zeroed = alloc.alloc_zeroed(big_align);
        assert!(!zeroed.is_null() && (zeroed as usize).is_multiple_of(512));
        check_zero(zeroed, 64);
        assert_eq!(alloc.slabs.page_bytes(), 0);
        let mut current = big_align;
        for new_size in [128usize, 1024, 64] {
            let moved = alloc.realloc(ptr, current, new_size);
            assert!(!moved.is_null() && (moved as usize).is_multiple_of(512));
            check(moved, current.size().min(new_size), 11);
            fill(moved, new_size, 11);
            ptr = moved;
            current = layout(new_size, 512);
        }
        check(ptr, 64, 11);
        alloc.dealloc(ptr, current);
        alloc.dealloc(zeroed, big_align);
    }
    #[test]
    fn shrink_and_free_tail_keeps_no_free_bytes_behind_large_block() {
        let mut alloc = TestAlloc::new(MockPages::new());
        let below_layout = layout(256 * 1024, 8);
        let below = alloc.alloc(below_layout);
        assert!(!below.is_null());
        let start = layout(512 * 1024, 8);
        let ptr = alloc.alloc(start);
        assert!(!ptr.is_null());
        fill(ptr, start.size(), 21);
        let three = layout(3 * 1024 * 1024, 8);
        assert_eq!(alloc.realloc(ptr, start, three.size()), ptr);
        check(ptr, start.size(), 21);
        fill(ptr, three.size(), 21);
        assert_flush(&alloc);
        let half = layout(512 * 1024, 8);
        assert_eq!(alloc.realloc(ptr, three, half.size()), ptr);
        check(ptr, half.size(), 21);
        assert_flush(&alloc);
        alloc.dealloc(below, below_layout);
        let mut extras = Vec::new();
        for (size, seed) in [(4096usize, 31u64), (8192, 32), (16384, 33), (32768, 34)] {
            let l = layout(size, 8);
            let p = alloc.alloc(l);
            assert!(!p.is_null() && (p as usize) + size <= ptr as usize);
            fill(p, size, seed);
            extras.push((p, l, seed));
        }
        let calls = alloc.heap.0.oom_handler.0 .3;
        let two = layout(2 * 1024 * 1024, 8);
        assert_eq!(alloc.realloc(ptr, half, two.size()), ptr);
        assert_eq!(alloc.heap.0.oom_handler.0 .3, calls);
        check(ptr, half.size(), 21);
        fill(ptr, two.size(), 21);
        assert_flush(&alloc);
        assert_eq!(alloc.realloc(ptr, two, three.size()), ptr);
        assert_eq!(alloc.heap.0.oom_handler.0 .3, calls);
        check(ptr, two.size(), 21);
        fill(ptr, three.size(), 21);
        let four = layout(4 * 1024 * 1024, 8);
        assert_eq!(alloc.realloc(ptr, three, four.size()), ptr);
        check(ptr, three.size(), 21);
        fill(ptr, four.size(), 21);
        alloc.dealloc(ptr, four);
        let calls = alloc.heap.0.oom_handler.0 .3;
        let a = layout(1024 * 1024, 8);
        let p1 = alloc.alloc(a);
        assert!(!p1.is_null());
        fill(p1, a.size(), 41);
        let p2 = alloc.alloc_zeroed(a);
        assert!(!p2.is_null());
        check_zero(p2, a.size());
        assert_eq!(alloc.heap.0.oom_handler.0 .3, calls);
        check(p1, a.size(), 41);
        for (p, l, seed) in extras {
            check(p, l.size(), seed);
            alloc.dealloc(p, l);
        }
        alloc.dealloc(p1, a);
        alloc.dealloc(p2, a);
    }
    #[test]
    fn realloc_across_256_byte_line_and_failed_grow_preserve_bytes() {
        let mut alloc = TestAlloc::new(MockPages::new());
        for (old_size, new_size, seed) in [
            (64usize, 512usize, 51u64),
            (256, 257, 52),
            (128, 1024 * 1024, 53),
            (1024, 128, 54),
            (257, 256, 55),
        ] {
            let old = layout(old_size, 8);
            let p = alloc.alloc(old);
            assert!(!p.is_null());
            fill(p, old_size, seed);
            let moved = alloc.realloc(p, old, new_size);
            assert!(!moved.is_null());
            check(moved, old_size.min(new_size), seed);
            alloc.dealloc(moved, layout(new_size, 8));
        }
        let big = layout(2 * 1024 * 1024, 8);
        let big_ptr = alloc.alloc(big);
        assert!(!big_ptr.is_null());
        fill(big_ptr, big.size(), 56);
        let small = alloc.realloc(big_ptr, big, 128);
        assert!(!small.is_null());
        check(small, 128, 56);
        let calls = alloc.heap.0.oom_handler.0 .3;
        let reuse = alloc.alloc(big);
        assert!(!reuse.is_null());
        assert_eq!(alloc.heap.0.oom_handler.0 .3, calls);
        fill(reuse, big.size(), 57);
        check(reuse, big.size(), 57);
        alloc.dealloc(small, layout(128, 8));
        alloc.dealloc(reuse, big);
        let live_small = layout(128, 8);
        let p_small = alloc.alloc(live_small);
        assert!(!p_small.is_null());
        fill(p_small, 128, 58);
        let live_big = layout(2 * 1024 * 1024, 8);
        let p_big = alloc.alloc(live_big);
        assert!(!p_big.is_null());
        fill(p_big, live_big.size(), 59);
        let used = alloc.heap.0.oom_handler.0 .1;
        alloc.heap.0.oom_handler.0 .2 = used;
        assert!(alloc
            .realloc(p_small, live_small, 2 * 1024 * 1024)
            .is_null());
        check(p_small, 128, 58);
        assert!(alloc.realloc(p_big, live_big, 3 * 1024 * 1024).is_null());
        check(p_big, live_big.size(), 59);
        fill(p_small, 128, 60);
        check(p_small, 128, 60);
        alloc.dealloc(p_small, live_small);
        alloc.dealloc(p_big, live_big);
    }
    #[test]
    fn pinned_move_copies_before_freeing_and_preserves_every_live_block() {
        let mut alloc = TestAlloc::new(MockPages::new());
        let mut live = Vec::new();
        for (i, kib) in [4usize, 8, 16, 24, 32, 48, 64, 128].iter().enumerate() {
            let (size, l) = (kib << 10, layout(kib << 10, 8));
            let p = alloc.alloc(l);
            assert!(!p.is_null());
            fill(p, size, 100 + i as u64);
            live.push((p, l, 100 + i as u64));
        }
        let tail_layout = layout(2 * 1024 * 1024, 8);
        let tail = alloc.alloc(tail_layout);
        assert!(!tail.is_null());
        fill(tail, tail_layout.size(), 71);
        let pinned_layout = layout(2 * 1024 * 1024 + 512 * 1024, 8);
        let pinned = alloc.alloc(pinned_layout);
        assert!(!pinned.is_null() && (pinned as usize) > (tail as usize));
        fill(pinned, pinned_layout.size(), 72);
        live.push((pinned, pinned_layout, 72));
        let moved = alloc.realloc(tail, tail_layout, 3 * 1024 * 1024);
        assert!(!moved.is_null() && moved != tail);
        check(moved, tail_layout.size(), 71);
        let moved_layout = layout(3 * 1024 * 1024, 8);
        fill(moved, moved_layout.size(), 71);
        live.push((moved, moved_layout, 71));
        let calls = alloc.heap.0.oom_handler.0 .3;
        let tiny = layout(64, 8);
        let slot = alloc.alloc(tiny);
        assert!(!slot.is_null());
        fill(slot, 64, 73);
        live.push((slot, tiny, 73));
        for (kib, seed) in [(512usize, 81u64), (256, 82), (128, 83), (64, 84)] {
            let (size, l) = (kib << 10, layout(kib << 10, 8));
            let p = alloc.alloc(l);
            assert!(!p.is_null());
            fill(p, size, seed);
            live.push((p, l, seed));
        }
        assert_eq!(alloc.heap.0.oom_handler.0 .3, calls);
        check_all(&live);
        for (p, l, _) in live {
            alloc.dealloc(p, l);
        }
    }
    #[test]
    fn grow_failure_and_oversized_requests_keep_heap_usable() {
        let mut alloc = TestAlloc::new(MockPages::new());
        let (live1_layout, live2_layout) = (layout(4 * 1024, 8), layout(64 * 1024, 8));
        let live1 = alloc.alloc(live1_layout);
        let live2 = alloc.alloc(live2_layout);
        assert!(!live1.is_null() && !live2.is_null());
        fill(live1, live1_layout.size(), 91);
        fill(live2, live2_layout.size(), 92);
        let hole_layout = layout(4 * 1024 * 1024, 8);
        let hole = alloc.alloc(hole_layout);
        assert!(!hole.is_null());
        let tail_layout = layout(2 * 1024 * 1024, 8);
        let tail = alloc.alloc(tail_layout);
        assert!(!tail.is_null());
        fill(tail, tail_layout.size(), 93);
        alloc.dealloc(hole, hole_layout);
        let max_layout = layout(isize::MAX as usize, 1);
        assert!(alloc.alloc(max_layout).is_null());
        assert!(alloc.alloc_zeroed(max_layout).is_null());
        for size in [isize::MAX as usize + 1, usize::MAX, usize::MAX - WASM_PAGE] {
            assert!(alloc.realloc(live2, live2_layout, size).is_null());
            assert!(alloc.realloc(tail, tail_layout, size).is_null());
        }
        check(live1, live1_layout.size(), 91);
        check(live2, live2_layout.size(), 92);
        check(tail, tail_layout.size(), 93);
        fill(tail, tail_layout.size(), 95);
        check(tail, tail_layout.size(), 95);
        let shrunk = alloc.realloc(tail, tail_layout, 1024 * 1024);
        assert_eq!(shrunk, tail);
        check(tail, 1024 * 1024, 95);
        let regrown = alloc.realloc(tail, layout(1024 * 1024, 8), tail_layout.size());
        assert_eq!(regrown, tail);
        check(tail, 1024 * 1024, 95);
        fill(tail, tail_layout.size(), 95);
        let used = alloc.heap.0.oom_handler.0 .1;
        alloc.heap.0.oom_handler.0 .2 = used;
        let moved = alloc.realloc(tail, tail_layout, 3 * 1024 * 1024);
        assert!(!moved.is_null() && moved != tail);
        check(moved, tail_layout.size(), 95);
        check_all(&[(live1, live1_layout, 91), (live2, live2_layout, 92)]);
        alloc.dealloc(moved, layout(3 * 1024 * 1024, 8));
        alloc.dealloc(live1, live1_layout);
        alloc.dealloc(live2, live2_layout);
    }
    #[test]
    fn two_large_blocks_grow_together_preserving_all_bytes() {
        let mut alloc = TestAlloc::new(MockPages::new());
        let mut a_layout = layout(256 * 1024, 8);
        let mut a = alloc.alloc(a_layout);
        fill(a, a_layout.size(), 61);
        let mut b_layout = layout(256 * 1024, 8);
        let mut b = alloc.alloc(b_layout);
        fill(b, b_layout.size(), 62);
        let s1_layout = layout(16 * 1024, 8);
        let s1 = alloc.alloc(s1_layout);
        fill(s1, s1_layout.size(), 63);
        let s2_layout = layout(128 * 1024, 8);
        let s2 = alloc.alloc(s2_layout);
        fill(s2, s2_layout.size(), 64);
        for shift in [19u32, 20, 21, 22] {
            let size = 1usize << shift;
            let next = alloc.realloc(a, a_layout, size);
            assert!(!next.is_null());
            check(next, a_layout.size(), 61);
            fill(next, size, 61);
            a = next;
            a_layout = layout(size, 8);
            check(b, b_layout.size(), 62);
            check(s1, s1_layout.size(), 63);
            check(s2, s2_layout.size(), 64);
            let next = alloc.realloc(b, b_layout, size);
            assert!(!next.is_null());
            check(next, b_layout.size(), 62);
            fill(next, size, 62);
            b = next;
            b_layout = layout(size, 8);
            check(a, a_layout.size(), 61);
            check(b, b_layout.size(), 62);
            check(s1, s1_layout.size(), 63);
            check(s2, s2_layout.size(), 64);
        }
        alloc.dealloc(a, a_layout);
        alloc.dealloc(b, b_layout);
        alloc.dealloc(s1, s1_layout);
        alloc.dealloc(s2, s2_layout);
    }
    fn next_rand(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }
    fn random_size(r: u64) -> usize {
        match r % 1000 {
            0 => 256 * 1024 + (r as usize % (3 * 1024 * 1024 - 256 * 1024)),
            1..=120 => 4096 + (r as usize % (60 * 1024)),
            _ => 16 + (r as usize % 4080),
        }
    }
    #[test]
    fn random_alloc_realloc_free_calloc_preserves_every_byte() {
        let mut alloc = TestAlloc::new(MockPages::new());
        let aligns = [1usize, 4, 8, 16, 64, 512, 16384];
        let mut state = 0x1234_5678_9abc_def0u64;
        let mut live: Vec<(*mut u8, Layout, u64)> = Vec::new();
        for step in 0..3000usize {
            let r = next_rand(&mut state);
            let op = r % 100;
            if live.is_empty() || (op < 45 && live.len() < 64) {
                let align = aligns[(r as usize / 100) % aligns.len()];
                let r2 = next_rand(&mut state);
                let sizes = [random_size(r2), 3 << 20];
                let size = sizes[(step == 137) as usize];
                let (l, seed) = (layout(size, align), step as u64 + 1);
                let zeroed = op.is_multiple_of(3);
                let p = alloc.alloc_raw(l, zeroed);
                assert!(!p.is_null(), "alloc failed at step {step}");
                let _ = zeroed.then(|| check_zero(p, size));
                fill(p, size, seed);
                live.push((p, l, seed));
                continue;
            }
            if op < 75 {
                let idx = (next_rand(&mut state) as usize) % live.len();
                let (old_ptr, old_layout, old_seed) = live[idx];
                let delta = step % 37 == 0 || idx == live.len() - 1 && step % 11 == 0;
                let candidate = random_size(next_rand(&mut state));
                let shrink =
                    old_layout.size() > candidate && next_rand(&mut state).is_multiple_of(2);
                let shrink_size =
                    old_layout.size() - (next_rand(&mut state) as usize % old_layout.size());
                let delta_size = old_layout.size() + 4 + (r as usize % 13);
                let new_size = [shrink_size, candidate][shrink as usize];
                let new_size = [new_size, delta_size][delta as usize].max(16);
                let moved = alloc.realloc(old_ptr, old_layout, new_size);
                assert!(!moved.is_null(), "realloc failed at step {step}");
                check(moved, old_layout.size().min(new_size), old_seed);
                fill(moved, new_size, old_seed);
                live[idx] = (moved, layout(new_size, old_layout.align()), old_seed);
                check_all(&live);
                continue;
            }
            let idx = (next_rand(&mut state) as usize) % live.len();
            let (ptr, l, seed) = live.swap_remove(idx);
            check(ptr, l.size(), seed);
            alloc.dealloc(ptr, l);
            check_all(&live);
        }
        check_all(&live);
        for (ptr, l, _) in live {
            alloc.dealloc(ptr, l);
        }
    }
}
