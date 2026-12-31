// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::small_alloc::Slabs;
use std::alloc::{GlobalAlloc, Layout};
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard};

static TEST_LOCK: Mutex<()> = Mutex::new(());
static HOOK_CALLS: AtomicUsize = AtomicUsize::new(0);
static HOOK_NESTED: AtomicUsize = AtomicUsize::new(0);
static HOOK_FREE_PTR: AtomicPtr<u8> = AtomicPtr::new(std::ptr::null_mut());
static HOOK_FREE_SIZE: AtomicUsize = AtomicUsize::new(0);

struct SwapTestGuard {
    _guard: MutexGuard<'static, ()>,
}

impl SwapTestGuard {
    fn new(pages: usize) -> Self {
        let guard = TEST_LOCK.lock().unwrap_or_else(|err| err.into_inner());
        reset_state(HostPages::with_capacity(pages));
        Self { _guard: guard }
    }
}

impl Drop for SwapTestGuard {
    fn drop(&mut self) {
        reset_state(HostPages::empty());
    }
}

fn reset_state(host: HostPages) {
    LIVE.store(0, Relaxed);
    BUDGET.store(usize::MAX, Relaxed);
    TRIGGER.store(usize::MAX, Relaxed);
    IN_ROUND.store(false, Relaxed);
    HOOK.store(std::ptr::null_mut(), Relaxed);
    ROUNDS.store(0, Relaxed);
    RESCUED.store(0, Relaxed);
    FREED.store(0, Relaxed);
    NULLS.store(0, Relaxed);
    PEAK.store(0, Relaxed);
    PEAK_WINDOW.store(0, Relaxed);
    NEXT_CHECK.store(0, Relaxed);
    REARM.store(false, Relaxed);
    HOOK_CALLS.store(0, Relaxed);
    HOOK_NESTED.store(0, Relaxed);
    HOOK_FREE_PTR.store(std::ptr::null_mut(), Relaxed);
    HOOK_FREE_SIZE.store(0, Relaxed);
    wind::heap::clear_cell_table_hint();
    let _ = wind::heap::take_room_request();
    // SAFETY: `TEST_LOCK` gives this test exclusive access to the global allocator state.
    // Replacing `SLABS` and `HEAP` drops the old host pages after slabs stop using them.
    unsafe {
        *SLABS.0.get() = Slabs::new();
        *HEAP.0.get() = TalcHeap::new(host);
    }
}

fn layout(size: usize, align: usize) -> Layout {
    Layout::from_size_align(size, align).unwrap()
}

fn alloc(layout: Layout) -> *mut u8 {
    // SAFETY: `layout` has a nonzero size and the guard serializes allocator access.
    // The returned block stays live until the matching deallocation below.
    let ptr = unsafe { SwapAlloc.alloc(layout) };
    assert!(!ptr.is_null(), "allocation failed for {layout:?}");
    ptr
}

fn alloc_zeroed(layout: Layout) -> *mut u8 {
    // SAFETY: `layout` has a nonzero size and the guard serializes allocator access.
    // The returned block stays live until the matching deallocation below.
    let ptr = unsafe { SwapAlloc.alloc_zeroed(layout) };
    assert!(!ptr.is_null(), "zeroed allocation failed for {layout:?}");
    ptr
}

fn dealloc(ptr: *mut u8, layout: Layout) {
    // SAFETY: `ptr` came from `alloc` or `alloc_zeroed` with the same layout.
    // The guard serializes allocator access and the block is freed exactly once.
    unsafe { SwapAlloc.dealloc(ptr, layout) };
}

fn realloc(ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
    // SAFETY: `ptr` is live with `layout` and `new_size` upholds realloc's contract.
    // The guard serializes allocator access and failure leaves `ptr` live.
    unsafe { SwapAlloc.realloc(ptr, layout, new_size) }
}

fn fill_byte(ptr: *mut u8, len: usize, byte: u8) {
    // SAFETY: `ptr` is a live allocation of at least `len` bytes.
    // Writing `len` bytes covers only that block.
    unsafe { ptr.write_bytes(byte, len) };
}

fn check_bytes(ptr: *mut u8, len: usize, byte: u8, label: &str) {
    let mut page = [0u8; 16 * 1024];
    page.fill(byte);
    // SAFETY: `ptr` is a live allocation of at least `len` bytes.
    // Comparing 16 KiB slices checks every byte without a per-byte loop.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    for (i, chunk) in bytes.chunks(page.len()).enumerate() {
        assert_eq!(chunk, &page[..chunk.len()], "{label} chunk {i}");
    }
}

fn stat_value(stats: &str, name: &str) -> i64 {
    let key = format!("\"{name}\":");
    let start = stats
        .find(&key)
        .unwrap_or_else(|| panic!("missing {name} in {stats}"))
        + key.len();
    let rest = &stats[start..];
    let end = rest.find([',', '}']).unwrap();
    rest[..end].parse().unwrap()
}

fn hook_rescue() -> usize {
    HOOK_CALLS.fetch_add(1, Relaxed);
    let ptr = HOOK_FREE_PTR.swap(std::ptr::null_mut(), Relaxed);
    let size = HOOK_FREE_SIZE.load(Relaxed);
    if ptr.is_null() {
        return 0;
    }
    let layout = Layout::from_size_align(size, 8).unwrap();
    // SAFETY: the test stored a live allocation of `size` bytes for this hook.
    // Freeing it inside the hook exercises reentry without holding an allocator borrow.
    unsafe { SwapAlloc.dealloc(ptr, layout) };
    let nested = Layout::from_size_align(128, 8).unwrap();
    // SAFETY: the nested allocation is balanced by the deallocation below.
    // `IN_ROUND` keeps pressure from running another hook while this one is active.
    let nested_ptr = unsafe { SwapAlloc.alloc(nested) };
    assert!(!nested_ptr.is_null());
    HOOK_NESTED.fetch_add(1, Relaxed);
    // SAFETY: `nested_ptr` came from `SwapAlloc.alloc` with `nested` and is still live.
    // Freeing it returns the slot before the hook returns to the pressure round.
    unsafe { SwapAlloc.dealloc(nested_ptr, nested) };
    size
}

fn hook_oom_free() -> usize {
    HOOK_CALLS.fetch_add(1, Relaxed);
    let ptr = HOOK_FREE_PTR.swap(std::ptr::null_mut(), Relaxed);
    let size = HOOK_FREE_SIZE.load(Relaxed);
    if ptr.is_null() {
        return 0;
    }
    let layout = Layout::from_size_align(size, 8).unwrap();
    // SAFETY: the test stored a live allocation of `size` bytes for this hook.
    // Freeing it returns space to talc so the allocator retry can reuse it.
    unsafe { SwapAlloc.dealloc(ptr, layout) };
    size
}

fn hook_noop() -> usize {
    HOOK_CALLS.fetch_add(1, Relaxed);
    0
}

fn hook_panic() -> usize {
    HOOK_CALLS.fetch_add(1, Relaxed);
    panic!("test hook panic");
}

fn realloc_keeps_bytes(old_size: usize, new_size: usize, align: usize, seed: u8) {
    let old_layout = layout(old_size, align);
    let ptr = alloc(old_layout);
    fill_byte(ptr, old_size, seed);
    let moved = realloc(ptr, old_layout, new_size);
    assert!(!moved.is_null());
    check_bytes(moved, old_size.min(new_size), seed, "realloc");
    dealloc(moved, layout(new_size, align));
}

#[test]
fn slab_and_heap_alloc_zeroed_dealloc_and_stats() {
    let _guard = SwapTestGuard::new(8);
    let layouts = [
        layout(1, 1),
        layout(16, 8),
        layout(44, 4),
        layout(256, 8),
        layout(64, 512),
        layout(512, 8),
        layout(65536, 8),
    ];
    let mut live: Vec<(*mut u8, Layout, u8)> = Vec::new();
    for (i, &l) in layouts.iter().enumerate() {
        let byte = i as u8 + 1;
        let p = alloc(l);
        assert!((p as usize).is_multiple_of(l.align()));
        fill_byte(p, l.size(), byte);
        live.push((p, l, byte));
        let z = alloc_zeroed(l);
        assert!((z as usize).is_multiple_of(l.align()));
        check_bytes(z, l.size(), 0, "zeroed");
        fill_byte(z, l.size(), byte ^ 0x80);
        live.push((z, l, byte ^ 0x80));
    }
    for &(p, l, byte) in &live {
        check_bytes(p, l.size(), byte, "preserved");
    }
    assert!(wasm_memory_bytes() > 0);
    let stats = stats_json();
    for key in [
        "liveBytes",
        "peakLiveBytes",
        "lifetimePeakLiveBytes",
        "wasmBytes",
        "slabPageBytes",
    ] {
        assert!(
            stats.contains(&format!("\"{key}\":")),
            "missing {key}: {stats}"
        );
    }
    let high_water = stat_value(&stats, "lifetimePeakLiveBytes");
    assert!(stat_value(&stats, "liveBytes") > 0);
    assert_eq!(stat_value(&stats, "peakLiveBytes"), high_water);
    let (first_ptr, first_layout, _) = live.remove(0);
    dealloc(first_ptr, first_layout);
    reset_peak_window();
    let after = stats_json();
    assert_eq!(stat_value(&after, "lifetimePeakLiveBytes"), high_water);
    assert!(stat_value(&after, "peakLiveBytes") < high_water);
    for (p, l, _) in live {
        dealloc(p, l);
    }
    assert_eq!(LIVE.load(Relaxed), 0);
}

#[test]
fn realloc_same_class_cross_class_and_heap_paths() {
    let _guard = SwapTestGuard::new(64);
    let top_old_layout = layout(128 * 1024, 8);
    let top_old = alloc(top_old_layout);
    fill_byte(top_old, top_old_layout.size(), 0x41);
    for (size, align, new_size) in [(16usize, 8usize, 16usize), (17, 4, 20)] {
        let l = layout(size, align);
        let p = alloc(l);
        fill_byte(p, size, 0x11);
        let same = realloc(p, l, new_size);
        assert_eq!(same, p);
        check_bytes(same, size.min(new_size), 0x11, "same-class");
        dealloc(same, layout(new_size, align));
    }
    for (old_size, new_size, align, seed) in [
        (16usize, 48usize, 8usize, 0x21u8),
        (200, 32, 8, 0x22),
        (128, 512, 8, 0x23),
        (256, 257, 8, 0x24),
        (512, 64, 8, 0x25),
        (257, 256, 8, 0x26),
    ] {
        realloc_keeps_bytes(old_size, new_size, align, seed);
    }
    let heap_layout = layout(512, 8);
    let heap_ptr = alloc(heap_layout);
    fill_byte(heap_ptr, heap_layout.size(), 0x31);
    let grown = realloc(heap_ptr, heap_layout, 4096);
    assert!(!grown.is_null());
    check_bytes(grown, 512, 0x31, "heap realloc");
    fill_byte(grown, 4096, 0x31);
    let shrunk = realloc(grown, layout(4096, 8), 1024);
    assert!(!shrunk.is_null());
    check_bytes(shrunk, 1024, 0x31, "heap realloc shrink");
    dealloc(shrunk, layout(1024, 8));
    wind::heap::CELL_TABLE.store(top_old as usize, Relaxed);
    let top_mid = realloc(top_old, top_old_layout, 512 * 1024);
    assert!(!top_mid.is_null() && top_mid != top_old);
    assert!((top_mid as usize) > (top_old as usize));
    check_bytes(top_mid, top_old_layout.size(), 0x41, "promotion");
    fill_byte(top_mid, 512 * 1024, 0x41);
    let below_layout = layout(200 * 1024, 8);
    let below = alloc(below_layout);
    assert!(!below.is_null() && (below as usize) < (top_mid as usize));
    fill_byte(below, below_layout.size(), 0x42);
    let top_mid_layout = layout(512 * 1024, 8);
    let top_grown = realloc(top_mid, top_mid_layout, 1024 * 1024);
    assert!((top_grown as usize) > (top_mid as usize));
    assert!((top_grown as usize) < (top_mid as usize) + top_mid_layout.size());
    check_bytes(top_grown, top_mid_layout.size(), 0x41, "slide");
    check_bytes(below, below_layout.size(), 0x42, "below");
    dealloc(below, below_layout);
    dealloc(top_grown, layout(1024 * 1024, 8));
    assert_eq!(LIVE.load(Relaxed), 0);
}

#[test]
fn pressure_hook_reentry_panic_and_budget_rearm() {
    let _guard = SwapTestGuard::new(80);
    let sac_layout = layout(256, 8);
    let sac = alloc(sac_layout);
    HOOK_FREE_PTR.store(sac, Relaxed);
    HOOK_FREE_SIZE.store(sac_layout.size(), Relaxed);
    set_hook(Some(hook_rescue));
    set_budget(64);
    let trigger_layout = layout(16, 8);
    let trigger = alloc(trigger_layout);
    assert_eq!(HOOK_CALLS.load(Relaxed), 1);
    assert_eq!(HOOK_NESTED.load(Relaxed), 1);
    assert_eq!(ROUNDS.load(Relaxed), 1);
    assert_eq!(RESCUED.load(Relaxed), 1);
    assert_eq!(FREED.load(Relaxed), sac_layout.size());
    assert!(!IN_ROUND.load(Relaxed));
    dealloc(trigger, trigger_layout);
    set_hook(None);
    set_budget(usize::MAX);
    let big_layout = layout(STEP + 8192, 8);
    let big = alloc(big_layout);
    set_hook(Some(hook_noop));
    set_budget(STEP + 4096);
    let small_layout = layout(128, 8);
    let small = alloc(small_layout);
    assert_eq!(ROUNDS.load(Relaxed), 2);
    assert!(REARM.load(Relaxed));
    assert_eq!(TRIGGER.load(Relaxed), LIVE.load(Relaxed) + STEP);
    dealloc(big, big_layout);
    assert!(!REARM.load(Relaxed));
    assert_eq!(TRIGGER.load(Relaxed), STEP + 4096);
    dealloc(small, small_layout);
    set_hook(Some(hook_panic));
    set_budget(100);
    let panic_calls = HOOK_CALLS.load(Relaxed);
    let panic_layout = layout(200, 8);
    let panic_block = alloc(panic_layout);
    assert_eq!(HOOK_CALLS.load(Relaxed), panic_calls + 1);
    assert_eq!(ROUNDS.load(Relaxed), 3);
    assert!(!IN_ROUND.load(Relaxed));
    assert!(REARM.load(Relaxed));
    dealloc(panic_block, panic_layout);
    set_hook(Some(hook_noop));
    set_budget(50);
    let rounds_before = ROUNDS.load(Relaxed);
    let next_layout = layout(100, 8);
    let next = alloc(next_layout);
    assert_eq!(ROUNDS.load(Relaxed), rounds_before + 1);
    assert!(!IN_ROUND.load(Relaxed));
    dealloc(next, next_layout);
    assert_eq!(LIVE.load(Relaxed), 0);
}

#[test]
fn oom_retries_after_hook_and_counts_nulls() {
    let _guard = SwapTestGuard::new(32);
    let sac_layout = layout(512 * 1024, 8);
    let sac_alloc = alloc(sac_layout);
    let sac_realloc = alloc(sac_layout);
    let old_layout = layout(128 * 1024, 8);
    let old = alloc(old_layout);
    fill_byte(old, old_layout.size(), 0xAB);
    {
        // SAFETY: the guard serializes allocator access and no allocator call is active.
        // Capping the page source prevents further growth while talc still owns its spans.
        let pages = unsafe { (*HEAP.0.get()).page_source_mut() };
        let used = pages.used_pages();
        pages.set_limit_pages(used);
    }
    set_hook(None);
    let nulls = NULLS.load(Relaxed);
    let fail_alloc_layout = layout(128 * 1024, 8);
    // SAFETY: the layout is valid and the capped page source forces a null result.
    // The returned pointer is checked before any use.
    let failed_alloc = unsafe { SwapAlloc.alloc(fail_alloc_layout) };
    assert!(failed_alloc.is_null());
    assert_eq!(NULLS.load(Relaxed), nulls + 1);
    let failed_realloc = realloc(old, old_layout, 512 * 1024);
    assert!(failed_realloc.is_null());
    assert_eq!(NULLS.load(Relaxed), nulls + 2);
    check_bytes(old, old_layout.size(), 0xAB, "old intact");
    HOOK_FREE_PTR.store(sac_alloc, Relaxed);
    HOOK_FREE_SIZE.store(sac_layout.size(), Relaxed);
    set_hook(Some(hook_oom_free));
    let retry = alloc(fail_alloc_layout);
    assert_eq!(HOOK_CALLS.load(Relaxed), 1);
    assert_eq!(NULLS.load(Relaxed), nulls + 2);
    check_bytes(old, old_layout.size(), 0xAB, "old after alloc retry");
    HOOK_FREE_PTR.store(sac_realloc, Relaxed);
    HOOK_FREE_SIZE.store(sac_layout.size(), Relaxed);
    let moved = realloc(old, old_layout, 512 * 1024);
    assert!(!moved.is_null());
    assert_eq!(HOOK_CALLS.load(Relaxed), 2);
    assert_eq!(NULLS.load(Relaxed), nulls + 2);
    check_bytes(moved, old_layout.size(), 0xAB, "realloc retry");
    dealloc(retry, fail_alloc_layout);
    dealloc(moved, layout(512 * 1024, 8));
    assert_eq!(LIVE.load(Relaxed), 0);
}

#[test]
fn try_alloc_zeroed_vec_returns_zeroed_bytes() {
    let _guard = SwapTestGuard::new(4);
    let empty = try_alloc_zeroed_vec(0).expect("zero length");
    assert!(empty.is_empty());
    let mut bytes = try_alloc_zeroed_vec(4096).expect("4096 bytes");
    assert_eq!(bytes.len(), 4096);
    check_bytes(bytes.as_mut_ptr(), bytes.len(), 0, "vec zero");
    bytes[0] = 7;
    bytes[4095] = 9;
    assert_eq!(bytes[0], 7);
    assert_eq!(bytes[4095], 9);
    drop(bytes);
}
