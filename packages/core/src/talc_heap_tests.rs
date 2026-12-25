// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::small_alloc::{class_of, is_small, Slabs};
use std::alloc::{GlobalAlloc, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard};
static TEST_LOCK: Mutex<()> = Mutex::new(());
static SLAB_HEAP: AtomicUsize = AtomicUsize::new(0);
struct MockPages(*mut u8, usize, usize, usize, bool);
impl MockPages {
    const TOTAL_PAGES: usize = 32 * 1024 * 1024 / WASM_PAGE;
    fn new() -> Self {
        let layout = Layout::from_size_align(Self::TOTAL_PAGES * WASM_PAGE, WASM_PAGE).unwrap();
        // SAFETY: the layout is valid and System returns a live aligned buffer or null.
        // The buffer is owned by MockPages and freed with the same layout in Drop.
        let base = unsafe { System.alloc_zeroed(layout) };
        assert!(!base.is_null());
        Self(base, 0, Self::TOTAL_PAGES, 0, true)
    }
    fn new_dirty() -> Self {
        let layout = Layout::from_size_align(Self::TOTAL_PAGES * WASM_PAGE, WASM_PAGE).unwrap();
        // SAFETY: the layout is valid and System returns a live aligned buffer or null.
        // The buffer is owned by MockPages and freed with the same layout in Drop.
        let base = unsafe { System.alloc(layout) };
        assert!(!base.is_null());
        // SAFETY: `base` is a live buffer of `TOTAL_PAGES * WASM_PAGE` bytes.
        // Filling it with a nonzero pattern makes fresh pages dirty for zeroing tests.
        unsafe { base.write_bytes(0xA5, Self::TOTAL_PAGES * WASM_PAGE) };
        Self(base, 0, Self::TOTAL_PAGES, 0, false)
    }
}
impl PageSource for MockPages {
    fn end_addr(&self) -> usize {
        self.0 as usize + self.1 * WASM_PAGE
    }
    fn total_bytes(&self) -> usize {
        self.1 * WASM_PAGE
    }
    fn grown_zeroed(&self) -> bool {
        self.4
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
unsafe fn test_alloc_chunk(bytes: usize) -> *mut u8 {
    let heap = SLAB_HEAP.load(Relaxed) as *mut TalcHeap<MockPages>;
    // SAFETY: TEST_LOCK keeps the published heap alive and exclusively borrowed.
    // The slab chunk is allocated with the same heap that TestAlloc owns.
    unsafe { (*heap).alloc(crate::small_alloc::chunk_layout(bytes), false) }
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
fn fill_byte(ptr: *mut u8, len: usize, byte: u8) {
    // SAFETY: `ptr` is a live block of at least `len` bytes from TestAlloc.
    // Writing `len` bytes covers only that block.
    unsafe { ptr.write_bytes(byte, len) };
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
fn pinned_move_grows_in_place_without_extra_reserve() {
    let mut alloc = TestAlloc::new(MockPages::new());
    let tail_layout = layout(4 * 1024 * 1024, 8);
    let tail = alloc.alloc(tail_layout);
    assert!(!tail.is_null());
    fill(tail, tail_layout.size(), 111);
    let pin_layout = layout(2 * 1024 * 1024, 8);
    let pin = alloc.alloc(pin_layout);
    assert!(!pin.is_null() && (pin as usize) > (tail as usize));
    fill(pin, pin_layout.size(), 112);
    let before_bytes = alloc.heap.0.oom_handler.0.total_bytes();
    let five = layout(5 * 1024 * 1024, 8);
    let moved = alloc.realloc(tail, tail_layout, five.size());
    let after_bytes = alloc.heap.0.oom_handler.0.total_bytes();
    assert!(!moved.is_null() && moved != tail && (moved as usize) > (pin as usize));
    assert!(after_bytes - before_bytes <= five.size() + WASM_PAGE);
    assert_flush(&alloc);
    check(moved, tail_layout.size(), 111);
    fill(moved, five.size(), 111);
    let calls = alloc.heap.0.oom_handler.0 .3;
    let hole_layout = layout(3 * 1024 * 1024, 8);
    let hole = alloc.alloc(hole_layout);
    assert!(!hole.is_null() && (hole as usize) < (pin as usize));
    assert_eq!(alloc.heap.0.oom_handler.0 .3, calls);
    fill(hole, hole_layout.size(), 113);
    let six = layout(6 * 1024 * 1024, 8);
    let grown = alloc.realloc(moved, five, six.size());
    assert_eq!(grown, moved);
    assert_flush(&alloc);
    check(grown, five.size(), 111);
    check(pin, pin_layout.size(), 112);
    check(hole, hole_layout.size(), 113);
    alloc.dealloc(grown, six);
    alloc.dealloc(hole, hole_layout);
    alloc.dealloc(pin, pin_layout);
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
            let shrink = old_layout.size() > candidate && next_rand(&mut state).is_multiple_of(2);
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
#[test]
fn top_block_promotes_slides_shrinks_and_frees_preserving_bytes() {
    let mut alloc = TestAlloc::new(MockPages::new());
    let (p0, s0, sb0, _, _) = memory_stats();
    let two = layout(2 * 1024 * 1024, 8);
    let a = alloc.alloc(two);
    assert!(!a.is_null());
    fill(a, two.size(), 201);
    wind::heap::CELL_TABLE.store(a as usize, Relaxed);
    let four = layout(4 * 1024 * 1024, 8);
    let a_top = alloc.realloc(a, two, four.size());
    assert!(!a_top.is_null() && a_top != a && (a_top as usize) > (a as usize));
    assert!(memory_stats().0 > p0);
    check(a_top, two.size(), 201);
    fill(a_top, four.size(), 201);
    let six = layout(6 * 1024 * 1024, 8);
    let a2 = alloc.realloc(a_top, four, six.size());
    assert_eq!(a2, a_top);
    check(a2, four.size(), 201);
    fill(a2, six.size(), 201);
    let b1_layout = layout(2 * 1024 * 1024 + 128 * 1024, 8);
    let b1 = alloc.alloc(b1_layout);
    assert!(!b1.is_null() && (b1 as usize) + b1_layout.size() <= a2 as usize);
    fill(b1, b1_layout.size(), 202);
    let eight = layout(8 * 1024 * 1024, 8);
    let a3 = alloc.realloc(a2, six, eight.size());
    assert!(!a3.is_null() && a3 != a2 && (a3 as usize) > (a2 as usize));
    let (_, s1, sb1, _, _) = memory_stats();
    assert!(s1 > s0 && sb1 >= sb0 + 6 * 1024 * 1024);
    check(a3, six.size(), 201);
    check(b1, b1_layout.size(), 202);
    fill(a3, eight.size(), 201);
    let end_at_eight = alloc.heap.0.oom_handler.0.end_addr();
    let one = layout(1024 * 1024, 8);
    let a4 = alloc.realloc(a3, eight, one.size());
    assert_eq!(a4, a3);
    assert_eq!(
        alloc.heap.0.oom_handler.4.end as usize,
        (a4 as usize) + one.size()
    );
    check(a4, one.size(), 201);
    check(b1, b1_layout.size(), 202);
    let a5 = alloc.realloc(a4, one, eight.size());
    assert_eq!(a5, a4);
    assert_eq!(alloc.heap.0.oom_handler.0.end_addr(), end_at_eight);
    check(a5, one.size(), 201);
    check(b1, b1_layout.size(), 202);
    alloc.dealloc(a5, eight);
    alloc.dealloc(b1, b1_layout);
    assert_eq!(wind::heap::cell_table_hint(), 0);
}
#[test]
fn top_block_gap_overflow_claims_above_and_reclaims_old_top() {
    let mut alloc = TestAlloc::new(MockPages::new());
    let (_, _, _, f0, _) = memory_stats();
    let one = layout(1024 * 1024, 8);
    let a = alloc.alloc(one);
    assert!(!a.is_null());
    fill(a, one.size(), 211);
    wind::heap::CELL_TABLE.store(a as usize, Relaxed);
    let four = layout(4 * 1024 * 1024, 8);
    let a_top = alloc.realloc(a, one, four.size());
    assert!(!a_top.is_null() && a_top != a);
    check(a_top, one.size(), 211);
    fill(a_top, four.size(), 211);
    let temp_layout = layout(4 * 1024 * 1024, 8);
    let temp_big = alloc.alloc(temp_layout);
    assert!(!temp_big.is_null() && (temp_big as usize) >= (a_top as usize) + 4 * 1024 * 1024);
    let (_, _, _, f1, fm1) = memory_stats();
    assert!(f1 > f0 && fm1 >= 4 * 1024 * 1024);
    assert!(!alloc.heap.0.oom_handler.4.at_end);
    fill(temp_big, temp_layout.size(), 212);
    check(a_top, four.size(), 211);
    alloc.dealloc(temp_big, temp_layout);
    assert!(alloc.heap.0.oom_handler.4.at_end);
    let calls = alloc.heap.0.oom_handler.0 .3;
    let five = layout(5 * 1024 * 1024, 8);
    let a_stay = alloc.realloc(a_top, four, five.size());
    assert_eq!(a_stay, a_top);
    assert_eq!(alloc.heap.0.oom_handler.0 .3, calls);
    check(a_stay, four.size(), 211);
    fill(a_stay, five.size(), 211);
    let top = alloc.heap.0.oom_handler.4;
    let heap_acme = alloc.heap.0.oom_handler.1.get_base_acme().unwrap().1 as usize;
    let gap = (top.base as usize) - heap_acme;
    let big_layout = layout(4 * 1024 * 1024, 8);
    let big = alloc.alloc(big_layout);
    assert!(!big.is_null() && (big as usize) >= (a_stay as usize) + 5 * 1024 * 1024);
    assert!(!alloc.heap.0.oom_handler.4.at_end);
    fill(big, big_layout.size(), 213);
    check(a_stay, five.size(), 211);
    let six = layout(6 * 1024 * 1024, 8);
    let a2 = alloc.realloc(a_stay, five, six.size());
    assert!(!a2.is_null() && (a2 as usize) >= (big as usize) + 4 * 1024 * 1024);
    check(a2, five.size(), 211);
    check(big, big_layout.size(), 213);
    fill(a2, six.size(), 211);
    let calls = alloc.heap.0.oom_handler.0 .3;
    let reuse_layout = layout(gap + five.size() - 64 * 1024, 8);
    let reuse = alloc.alloc(reuse_layout);
    assert!(
        !reuse.is_null()
            && alloc.heap.0.oom_handler.0 .3 == calls
            && (reuse as usize) < (big as usize)
    );
    fill(reuse, reuse_layout.size(), 214);
    let eight = layout(8 * 1024 * 1024, 8);
    let a3 = alloc.realloc(a2, six, eight.size());
    assert!(!a3.is_null() && (a3 as usize) >= (a2 as usize));
    check(a3, six.size(), 211);
    check(big, big_layout.size(), 213);
    check(reuse, reuse_layout.size(), 214);
    fill(a3, eight.size(), 211);
    let fallbacks = memory_stats().3;
    let after_layout = layout(512 * 1024, 8);
    let after = alloc.alloc(after_layout);
    assert!(
        !after.is_null()
            && memory_stats().3 == fallbacks
            && (after as usize) + after_layout.size() <= a3 as usize
    );
    fill(after, after_layout.size(), 215);
    check_all(&[
        (a3, eight, 211),
        (big, big_layout, 213),
        (reuse, reuse_layout, 214),
        (after, after_layout, 215),
    ]);
    alloc.dealloc(after, after_layout);
    alloc.dealloc(a3, eight);
    alloc.dealloc(big, big_layout);
    alloc.dealloc(reuse, reuse_layout);
    wind::heap::clear_cell_table_hint();
}
#[test]
fn two_tables_grow_in_turn_and_second_promotes_after_first_is_freed() {
    let mut alloc = TestAlloc::new(MockPages::new());
    let two = layout(2 * 1024 * 1024, 8);
    let a = alloc.alloc(two);
    assert!(!a.is_null());
    fill(a, two.size(), 221);
    wind::heap::CELL_TABLE.store(a as usize, Relaxed);
    let four = layout(4 * 1024 * 1024, 8);
    let a_top = alloc.realloc(a, two, four.size());
    assert!(!a_top.is_null() && a_top != a);
    check(a_top, two.size(), 221);
    fill(a_top, four.size(), 221);
    let one = layout(1024 * 1024, 8);
    let b = alloc.alloc(one);
    assert!(!b.is_null());
    fill(b, one.size(), 222);
    wind::heap::CELL_TABLE.store(b as usize, Relaxed);
    let b2 = alloc.realloc(b, one, two.size());
    assert!(!b2.is_null());
    check(b2, one.size(), 222);
    fill(b2, two.size(), 222);
    assert_eq!(alloc.heap.0.oom_handler.4.base, a_top);
    check(a_top, four.size(), 221);
    let five = layout(5 * 1024 * 1024, 8);
    let a5 = alloc.realloc(a_top, four, five.size());
    assert!(!a5.is_null());
    check(a5, four.size(), 221);
    fill(a5, five.size(), 221);
    check(b2, two.size(), 222);
    let three = layout(3 * 1024 * 1024, 8);
    wind::heap::CELL_TABLE.store(b2 as usize, Relaxed);
    let b3 = alloc.realloc(b2, two, three.size());
    assert!(!b3.is_null());
    check(b3, two.size(), 222);
    fill(b3, three.size(), 222);
    assert_eq!(alloc.heap.0.oom_handler.4.base, a5);
    check(a5, five.size(), 221);
    wind::heap::CELL_TABLE.store(b3 as usize, Relaxed);
    alloc.dealloc(a5, five);
    assert!(alloc.heap.0.oom_handler.4.base.is_null());
    check(b3, three.size(), 222);
    wind::heap::CELL_TABLE.store(b3 as usize, Relaxed);
    let b4 = alloc.realloc(b3, three, four.size());
    assert!(!b4.is_null());
    check(b4, three.size(), 222);
    fill(b4, four.size(), 222);
    assert_eq!(alloc.heap.0.oom_handler.4.base, b4);
    alloc.dealloc(b4, four);
    wind::heap::clear_cell_table_hint();
}
#[test]
fn small_table_promotes_at_256_kib_and_reuses_mapped_tail() {
    let mut alloc = TestAlloc::new(MockPages::new());
    let small = layout(128 * 1024, 8);
    let a = alloc.alloc(small);
    assert!(!a.is_null());
    fill(a, small.size(), 231);
    let tmp_layout = layout(4 * 1024 * 1024, 8);
    let tmp = alloc.alloc(tmp_layout);
    assert!(!tmp.is_null());
    fill(tmp, tmp_layout.size(), 232);
    check(a, small.size(), 231);
    alloc.dealloc(tmp, tmp_layout);
    let before = alloc.heap.0.oom_handler.0.total_bytes();
    wind::heap::CELL_TABLE.store(a as usize, Relaxed);
    let two_fifty_six = layout(256 * 1024, 8);
    let a_top = alloc.realloc(a, small, two_fifty_six.size());
    assert!(!a_top.is_null() && a_top != a);
    check(a_top, small.size(), 231);
    fill(a_top, two_fifty_six.size(), 231);
    let mut size = 256 * 1024;
    while size < 1152 * 1024 {
        let next = size + 128 * 1024;
        let old = layout(size, 8);
        let moved = alloc.realloc(a_top, old, next);
        assert_eq!(moved, a_top);
        check(a_top, size, 231);
        fill(a_top, next, 231);
        size = next;
    }
    assert_eq!(alloc.heap.0.oom_handler.0.total_bytes(), before);
    check(a_top, 1024 * 1024, 231);
    alloc.dealloc(a_top, layout(1152 * 1024, 8));
    wind::heap::clear_cell_table_hint();
}

#[test]
fn ensure_room_below_skips_when_free_bin_fits_and_slides_for_tail_or_pinned() {
    let mut alloc = TestAlloc::new(MockPages::new());
    let hole_layout = layout(2 * 1024 * 1024, 8);
    let hole = alloc.alloc(hole_layout);
    assert!(!hole.is_null());
    let one = layout(1024 * 1024, 8);
    let a = alloc.alloc(one);
    assert!(!a.is_null());
    fill(a, one.size(), 241);
    alloc.dealloc(hole, hole_layout);
    wind::heap::CELL_TABLE.store(a as usize, Relaxed);
    let four = layout(4 * 1024 * 1024, 8);
    let a_top = alloc.realloc(a, one, four.size());
    assert!(!a_top.is_null() && a_top != a);
    check(a_top, one.size(), 241);
    fill(a_top, four.size(), 241);
    let four_m16 = layout(four.size() - 16, 8);
    wind::heap::set_room_request(0, 0, 1800 * 1024);
    let (_, s0, _, _, _) = memory_stats();
    let a1 = alloc.realloc(a_top, four, four_m16.size());
    assert_eq!(a1, a_top);
    assert_eq!(memory_stats().1, s0);
    check(a1, four_m16.size(), 241);
    let eat_layout = layout(2 * 1024 * 1024, 8);
    let eat = alloc.alloc(eat_layout);
    assert!(!eat.is_null());
    fill(eat, eat_layout.size(), 242);
    let a1b = alloc.realloc(a1, four_m16, four.size());
    assert_eq!(a1b, a1);
    fill(a1b, four.size(), 241);
    let tail_layout = layout(1024 * 1024, 8);
    let tail_list = alloc.alloc(tail_layout);
    assert!(!tail_list.is_null() && (tail_list as usize) + tail_layout.size() <= a1b as usize);
    fill(tail_list, tail_layout.size(), 243);
    let (_, s1, _, _, _) = memory_stats();
    wind::heap::set_room_request(tail_list as usize, tail_layout.size(), 2 * 1024 * 1024);
    let a2 = alloc.realloc(a1b, four, four_m16.size());
    assert!(!a2.is_null() && (a2 as usize) > (a1b as usize));
    assert!(memory_stats().1 > s1);
    let two = layout(2 * 1024 * 1024, 8);
    let tail_list2 = alloc.realloc(tail_list, tail_layout, two.size());
    assert_eq!(tail_list2, tail_list);
    check(tail_list2, tail_layout.size(), 243);
    fill(tail_list2, two.size(), 243);
    let pin_layout = layout(512 * 1024, 8);
    let pin = alloc.alloc(pin_layout);
    assert!(!pin.is_null());
    assert!((pin as usize) > (tail_list2 as usize) && (pin as usize) < (a2 as usize));
    fill(pin, pin_layout.size(), 244);
    let (_, s2, _, f2, _) = memory_stats();
    wind::heap::set_room_request(tail_list2 as usize, two.size(), four.size());
    let a3 = alloc.realloc(a2, four_m16, four_m16.size() - 16);
    assert!(!a3.is_null() && (a3 as usize) > (a2 as usize));
    assert!(memory_stats().1 > s2);
    let four_list = layout(4 * 1024 * 1024, 8);
    let tail_list3 = alloc.realloc(tail_list2, two, four_list.size());
    assert!(!tail_list3.is_null());
    assert!((tail_list3 as usize) + four_list.size() <= a3 as usize);
    assert_eq!(memory_stats().3, f2);
    check(a3, four_m16.size() - 16, 241);
    check(eat, eat_layout.size(), 242);
    check(pin, pin_layout.size(), 244);
    check(tail_list3, two.size(), 243);
    fill(tail_list3, four_list.size(), 243);
    check(tail_list3, four_list.size(), 243);
    check(a3, four_m16.size() - 16, 241);
    alloc.dealloc(a3, layout(four_m16.size() - 16, 8));
    alloc.dealloc(eat, eat_layout);
    alloc.dealloc(pin, pin_layout);
    alloc.dealloc(tail_list3, four_list);
    wind::heap::clear_cell_table_hint();
}

#[test]
fn hi_span_trims_freed_bottom_and_top_extends_in_place() {
    let mut alloc = TestAlloc::new(MockPages::new());
    let one = layout(1024 * 1024, 8);
    let a = alloc.alloc(one);
    assert!(!a.is_null());
    fill(a, one.size(), 251);
    wind::heap::CELL_TABLE.store(a as usize, Relaxed);
    let four = layout(4 * 1024 * 1024, 8);
    let a_top = alloc.realloc(a, one, four.size());
    assert!(!a_top.is_null() && a_top != a);
    fill(a_top, four.size(), 251);
    let ast_layout = layout(4 * 1024 * 1024, 8);
    let ast = alloc.alloc(ast_layout);
    assert!(!ast.is_null() && (ast as usize) >= (a_top as usize) + four.size());
    assert!(!alloc.heap.0.oom_handler.4.at_end);
    fill(ast, ast_layout.size(), 252);
    let keep_layout = layout(2 * 1024 * 1024, 8);
    let keep = alloc.alloc(keep_layout);
    assert!(!keep.is_null() && (keep as usize) >= (ast as usize) + ast_layout.size());
    fill(keep, keep_layout.size(), 253);
    alloc.dealloc(ast, ast_layout);
    assert!(!alloc.heap.0.oom_handler.4.at_end);
    let (_, s0, _, _, _) = memory_stats();
    let calls = alloc.heap.0.oom_handler.0 .3;
    let seven = layout(7 * 1024 * 1024, 8);
    let a2 = alloc.realloc(a_top, four, seven.size());
    assert_eq!(a2, a_top);
    assert_eq!(memory_stats().1, s0);
    assert_eq!(alloc.heap.0.oom_handler.0 .3, calls);
    check(a2, four.size(), 251);
    check(keep, keep_layout.size(), 253);
    fill(a2, seven.size(), 251);
    alloc.dealloc(keep, keep_layout);
    assert!(alloc.heap.0.oom_handler.4.at_end);
    let nine = layout(9 * 1024 * 1024, 8);
    let a3 = alloc.realloc(a2, seven, nine.size());
    assert!(!a3.is_null());
    check(a3, seven.size(), 251);
    alloc.dealloc(a3, nine);
    wind::heap::clear_cell_table_hint();
}

#[test]
fn alloc_zeroed_skips_fresh_and_clears_reuse_shrink_slide_aligned_and_hi_span() {
    let mut alloc = TestAlloc::new(MockPages::new());
    let init_layout = layout(512 * 1024, 8);
    let init = alloc.alloc(init_layout);
    assert!(!init.is_null());
    fill_byte(init, init_layout.size(), 0xA5);
    alloc.dealloc(init, init_layout);
    let s0 = alloc.heap.1;
    let four = layout(4 << 20, 8);
    let p = alloc.alloc_zeroed(four);
    assert!(!p.is_null());
    check_zero(p, four.size());
    assert!(alloc.heap.1 - s0 >= (3 << 20));
    fill_byte(p, four.size(), 0x5A);
    alloc.dealloc(p, four);
    let s1 = alloc.heap.1;
    let p2 = alloc.alloc_zeroed(four);
    assert!(!p2.is_null());
    check_zero(p2, four.size());
    assert_eq!(alloc.heap.1, s1);
    fill_byte(p2, four.size(), 0x3C);
    alloc.dealloc(p2, four);
    let one = layout(1 << 20, 8);
    let top = alloc.alloc(one);
    assert!(!top.is_null());
    fill_byte(top, one.size(), 0xEE);
    wind::heap::CELL_TABLE.store(top as usize, Relaxed);
    let top4 = alloc.realloc(top, one, four.size());
    assert!(!top4.is_null() && top4 != top);
    fill_byte(top4, four.size(), 0xEE);
    let two = layout(2 << 20, 8);
    let top2 = alloc.realloc(top4, four, two.size());
    assert_eq!(top2, top4);
    let list_layout = layout(1 << 20, 8);
    let list = alloc.alloc(list_layout);
    assert!(!list.is_null());
    fill_byte(list, list_layout.size(), 0x42);
    let top_base = alloc.heap.0.oom_handler.4.base as usize;
    let heap_acme = alloc.heap.0.oom_handler.1.get_base_acme().unwrap().1 as usize;
    let gap = top_base - heap_acme;
    wind::heap::set_room_request(0, 0, gap - 256 * 1024 + 1);
    let two_m16 = layout(two.size() - 16, 8);
    let (_, slides, _, _, _) = memory_stats();
    let top3 = alloc.realloc(top2, two, two_m16.size());
    assert!(!top3.is_null());
    assert!(memory_stats().1 > slides);
    let hi_layout = layout(2 << 20, 8);
    let hi = alloc.alloc_zeroed(hi_layout);
    assert!(!hi.is_null());
    assert!((hi as usize) >= (top3 as usize) + two_m16.size());
    check_zero(hi, hi_layout.size());
    assert!(alloc.heap.1 > s1);
    fill_byte(hi, hi_layout.size(), 0x77);
    alloc.dealloc(hi, hi_layout);
    alloc.dealloc(top3, two_m16);
    alloc.dealloc(list, list_layout);
    for (size, align) in [
        (128usize, 8usize),
        (512, 8),
        (4096, 4096),
        (65536, 65536),
        (3 << 20, 4096),
        (6 << 20, 65536),
    ] {
        let l = layout(size, align);
        let ptr = alloc.alloc_zeroed(l);
        assert!(!ptr.is_null());
        assert!((ptr as usize).is_multiple_of(align));
        check_zero(ptr, size);
        alloc.dealloc(ptr, l);
    }
    wind::heap::clear_cell_table_hint();
}
#[test]
fn alloc_zeroed_two_grows_clears_first_grow_tag() {
    struct TwoGrowOom(HeapOom<MockPages>, usize, usize);
    impl OomHandler for TwoGrowOom {
        fn handle_oom(talc: &mut Talc<Self>, layout: Layout) -> Result<(), ()> {
            if talc.oom_handler.0 .1.is_empty() {
                let pages = 16;
                let base = {
                    let oom = &mut talc.oom_handler.0;
                    // SAFETY: this is the first heap and `pages` fits the mock source.
                    // Growing the source returns the old end and leaves memory unchanged.
                    unsafe { oom.0.grow(pages) }
                };
                if base.is_null() {
                    return Err(());
                }
                let mem_end = base.wrapping_add(pages * WASM_PAGE);
                // SAFETY: `base..mem_end` is fresh memory grown from the mock source.
                // Claiming it initializes talc metadata before any allocation.
                let claimed = unsafe { talc.claim(Span::new(base, mem_end))? };
                let oom = &mut talc.oom_handler.0;
                oom.1 = claimed;
                oom.2 = mem_end;
                oom.6 = 0;
                return Ok(());
            }
            talc.oom_handler.1 += 1;
            let call = talc.oom_handler.1;
            if call == 1 {
                let (heap, base, new_acme, old_acme, mid) = {
                    let oom = &mut talc.oom_handler.0;
                    oom.6 = 0;
                    let heap = oom.1;
                    let (base, old_acme_ptr) = heap.get_base_acme().ok_or(())?;
                    let old_acme = old_acme_ptr as usize;
                    let mid = (oom.2 as usize).checked_add(2 << 20).ok_or(())?;
                    // SAFETY: `mid` is above the current memory end and within the mock source.
                    // Growing to `mid` leaves live blocks untouched and records fresh_from.
                    let new_acme = unsafe { oom.grow_mem_to(mid, mid)? };
                    (heap, base, new_acme, old_acme, mid)
                };
                // SAFETY: `heap` is the live span and `new_acme` stays within grown memory.
                // Extending it registers a free gap ending at `mid`.
                let next_heap = unsafe { talc.extend(heap, Span::new(base, new_acme)) };
                let (_, next_acme) = next_heap.get_base_acme().ok_or(())?;
                if (next_acme as usize) <= old_acme {
                    return Err(());
                }
                talc.oom_handler.0 .1 = next_heap;
                talc.oom_handler.2 = mid;
                return Ok(());
            }
            let heap = talc.oom_handler.0 .1;
            let (base, old_acme_ptr) = heap.get_base_acme().ok_or(())?;
            let old_acme = old_acme_ptr as usize;
            let base_addr = base as usize;
            // SAFETY: `heap` is this allocator's live span and reading it mutates nothing.
            // Its allocated span bounds the live blocks used to size the extension.
            let alloc_span = unsafe { talc.get_allocated_span(heap) };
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
            let target_acme = if size >= LARGE_MIN {
                exact_end
            } else {
                let offset = exact_end.checked_sub(base_addr).ok_or(())?;
                let rounded = offset.div_ceil(WASM_PAGE) * WASM_PAGE;
                base_addr.checked_add(rounded).ok_or(())?
            };
            let new_acme = {
                let oom = &mut talc.oom_handler.0;
                oom.6 = 0;
                // SAFETY: `target_acme` is above the current heap acme and within the source.
                // Growing to it records the pre-grow memory end as fresh_from.
                unsafe { oom.grow_mem_to(target_acme, exact_end)? }
            };
            // SAFETY: `heap` is the live span and `new_acme` stays within grown memory.
            // Extending it keeps all live blocks inside the heap.
            let next_heap = unsafe { talc.extend(heap, Span::new(base, new_acme)) };
            let (_, next_acme) = next_heap.get_base_acme().ok_or(())?;
            if (next_acme as usize) <= old_acme {
                return Err(());
            }
            talc.oom_handler.0 .1 = next_heap;
            if size >= LARGE_MIN {
                talc.oom_handler.0 .3 = true;
            }
            Ok(())
        }
    }
    let mut talc = Talc::new(TwoGrowOom(HeapOom::new(MockPages::new()), 0, 0));
    let init_layout = layout(512 * 1024, 8);
    // SAFETY: the talc allocator is live and `init_layout` has nonzero size.
    // The returned block is freed below with the same layout.
    let init = unsafe { talc.malloc(init_layout) }.expect("initial allocation");
    fill_byte(init.as_ptr(), init_layout.size(), 0xA5);
    // SAFETY: `init` came from `talc.malloc` with `init_layout` and is still live.
    // Freeing it returns the block to talc's bins before the target allocation.
    unsafe { talc.free(init, init_layout) };
    talc.oom_handler.1 = 0;
    talc.oom_handler.2 = 0;
    let target_layout = layout(4 << 20, 8);
    // SAFETY: the talc allocator is live and `target_layout` has nonzero size.
    // The returned block is not freed because the test only checks zeroing in place.
    let ptr = unsafe { talc.malloc(target_layout) }.expect("4 MiB allocation");
    assert_eq!(talc.oom_handler.1, 2);
    let mid = talc.oom_handler.2;
    let fresh_from = talc.oom_handler.0 .6;
    let p = ptr.as_ptr();
    let tag_addr = mid - TAG_SIZE;
    assert!(tag_addr > p as usize + ZERO_GUARD);
    assert!(tag_addr < p as usize + (4 << 20) - ZERO_GUARD);
    // SAFETY: `tag_addr` lies inside the live block and is word-aligned.
    // Reading it observes talc's first-grow footer before zeroing runs.
    let tag_word = unsafe { (tag_addr as *const usize).read_unaligned() };
    assert_ne!(tag_word, 0);
    // SAFETY: `p` is live for 4 MiB and `fresh_from` is the last grow's pre-grow end.
    // Zeroing verifies the first grow's tag is cleared as part of the guarded prefix.
    let skipped = unsafe { zero_allocated(p, 4 << 20, fresh_from, true) };
    assert!(skipped >= (1 << 20));
    check_zero(p, 4 << 20);
}
#[test]
fn alloc_zeroed_dirty_page_source_clears_everything() {
    let mut alloc = TestAlloc::new(MockPages::new_dirty());
    let init_layout = layout(512 * 1024, 8);
    let init = alloc.alloc(init_layout);
    assert!(!init.is_null());
    fill_byte(init, init_layout.size(), 0xA5);
    let two = layout(2 << 20, 8);
    let p = alloc.alloc_zeroed(two);
    assert!(!p.is_null());
    assert_eq!(alloc.heap.1, 0);
    check_zero(p, two.size());
    alloc.dealloc(p, two);
    alloc.dealloc(init, init_layout);
}
#[test]
fn shrink_top_tail_is_reused_by_hi_span_without_growing_memory() {
    let mut alloc = TestAlloc::new(MockPages::new());
    let one = layout(1 << 20, 8);
    let top = alloc.alloc(one);
    assert!(!top.is_null());
    fill_byte(top, one.size(), 0xDD);
    wind::heap::CELL_TABLE.store(top as usize, Relaxed);
    let four = layout(4 << 20, 8);
    let top4 = alloc.realloc(top, one, four.size());
    assert!(!top4.is_null() && top4 != top);
    fill_byte(top4, four.size(), 0xDD);
    let end_at_four = alloc.heap.0.oom_handler.0.end_addr();
    let top1 = alloc.realloc(top4, four, one.size());
    assert_eq!(top1, top4);
    assert_eq!(
        alloc.heap.0.oom_handler.4.end as usize,
        (top1 as usize) + one.size()
    );
    let skipped_before = alloc.heap.1;
    let two = layout(2 << 20, 8);
    let hi = alloc.alloc_zeroed(two);
    assert!(!hi.is_null());
    assert!((hi as usize) >= (top1 as usize) + one.size());
    assert_eq!(alloc.heap.0.oom_handler.0.end_addr(), end_at_four);
    assert_eq!(alloc.heap.1, skipped_before);
    check_zero(hi, two.size());
    alloc.dealloc(hi, two);
    assert!(alloc.heap.0.oom_handler.4.at_end);
    let top4_again = alloc.realloc(top1, one, four.size());
    assert_eq!(top4_again, top1);
    assert_eq!(alloc.heap.0.oom_handler.0.end_addr(), end_at_four);
    alloc.dealloc(top4_again, four);
    assert_eq!(wind::heap::cell_table_hint(), 0);
}

#[test]
fn low_gap_tripwire_signals_and_refills_without_pinning() {
    let mut alloc = TestAlloc::new(MockPages::new());
    let one = layout(1024 * 1024, 8);
    let a = alloc.alloc(one);
    assert!(!a.is_null());
    fill(a, one.size(), 251);
    let anchor_layout = layout(64 * 1024, 8);
    let anchor = alloc.alloc(anchor_layout);
    assert!(!anchor.is_null());
    fill(anchor, anchor_layout.size(), 250);
    wind::heap::CELL_TABLE.store(a as usize, Relaxed);
    let two = layout(2 * 1024 * 1024, 8);
    let a_top = alloc.realloc(a, one, two.size());
    assert!(!a_top.is_null() && a_top != a);
    fill(a_top, two.size(), 251);
    let fill_hole = alloc.alloc(one);
    assert!(!fill_hole.is_null() && (fill_hole as usize) < (anchor as usize));
    fill(fill_hole, one.size(), 249);
    let _ = wind::heap::take_low_gap();
    let fb0 = memory_stats().3;
    let mid = layout(160 * 1024, 8);
    let p = alloc.alloc(mid);
    assert!(!p.is_null());
    assert_eq!(memory_stats().3, fb0);
    assert!((p as usize) + mid.size() <= a_top as usize);
    assert!(alloc.heap.0.oom_handler.4.at_end);
    assert!(wind::heap::take_low_gap());
    fill(p, mid.size(), 252);
    wind::heap::set_room_request(0, 0, 1);
    let two_m16 = layout(two.size() - 16, 8);
    let a1 = alloc.realloc(a_top, two, two_m16.size());
    assert!(!a1.is_null() && (a1 as usize) > (a_top as usize));
    assert!(alloc.heap.0.oom_handler.4.at_end);
    check(a1, two_m16.size(), 251);
    check(p, mid.size(), 252);
    check(anchor, anchor_layout.size(), 250);
    check(fill_hole, one.size(), 249);
    alloc.dealloc(p, mid);
    alloc.dealloc(a1, two_m16);
    alloc.dealloc(fill_hole, one);
    alloc.dealloc(anchor, anchor_layout);
    wind::heap::clear_cell_table_hint();
}

#[test]
fn small_top_stays_put_when_idle_and_unpins_when_growing_above_small_hi_span() {
    let mut alloc = TestAlloc::new(MockPages::new());
    let one = layout(1024 * 1024, 8);
    let a = alloc.alloc(one);
    assert!(!a.is_null());
    fill(a, one.size(), 253);
    let anchor_layout = layout(64 * 1024, 8);
    let anchor = alloc.alloc(anchor_layout);
    assert!(!anchor.is_null());
    fill(anchor, anchor_layout.size(), 250);
    wind::heap::CELL_TABLE.store(a as usize, Relaxed);
    let two = layout(2 * 1024 * 1024, 8);
    let a_top = alloc.realloc(a, one, two.size());
    assert!(!a_top.is_null() && a_top != a);
    fill(a_top, two.size(), 253);
    let fill_hole = alloc.alloc(one);
    assert!(!fill_hole.is_null() && (fill_hole as usize) < (anchor as usize));
    fill(fill_hole, one.size(), 249);
    let temp_layout = layout(512 * 1024, 8);
    let temp = alloc.alloc(temp_layout);
    assert!(!temp.is_null() && !alloc.heap.0.oom_handler.4.at_end);
    let pin_layout = layout(512 * 1024, 8);
    let pin = alloc.alloc(pin_layout);
    assert!(!pin.is_null());
    fill(pin, pin_layout.size(), 254);
    alloc.dealloc(temp, temp_layout);
    assert!(!alloc.heap.0.oom_handler.4.at_end);
    wind::heap::set_room_request(0, 0, 1);
    let two_m16 = layout(two.size() - 16, 8);
    let a_idle = alloc.realloc(a_top, two, two_m16.size());
    assert_eq!(a_idle, a_top);
    assert!(!alloc.heap.0.oom_handler.4.at_end);
    let grown = layout(two.size() + 256 * 1024, 8);
    let a1 = alloc.realloc(a_idle, two_m16, grown.size());
    assert!(!a1.is_null());
    assert!((a1 as usize) >= (pin as usize) + pin_layout.size());
    assert!(alloc.heap.0.oom_handler.4.at_end);
    let hi_acme = alloc.heap.0.oom_handler.1.get_base_acme().unwrap().1 as usize;
    assert!((a1 as usize) - hi_acme >= 128 * 1024);
    check(a1, two_m16.size(), 253);
    check(pin, pin_layout.size(), 254);
    check(anchor, anchor_layout.size(), 250);
    check(fill_hole, one.size(), 249);
    alloc.dealloc(pin, pin_layout);
    alloc.dealloc(a1, grown);
    alloc.dealloc(fill_hole, one);
    alloc.dealloc(anchor, anchor_layout);
    wind::heap::clear_cell_table_hint();
}
