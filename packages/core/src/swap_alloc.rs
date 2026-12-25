// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The global allocator: small requests from size-class slabs, the rest from a talc heap.
// Live bytes are counted so pressure forces a Wind code swap before a grow can fail.

use crate::small_alloc::{Slabs, chunk_layout, class_of, is_small};
use crate::talc_heap::{PageSource, TalcHeap, WASM_PAGE};
use std::alloc::{GlobalAlloc, Layout};
use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering::Relaxed};

const STEP: usize = 4 << 20;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static BUDGET: AtomicUsize = AtomicUsize::new(usize::MAX);
static TRIGGER: AtomicUsize = AtomicUsize::new(usize::MAX);
static IN_ROUND: AtomicBool = AtomicBool::new(false);
static HOOK: AtomicPtr<()> = AtomicPtr::new(std::ptr::null_mut());
static ROUNDS: AtomicUsize = AtomicUsize::new(0);
static RESCUED: AtomicUsize = AtomicUsize::new(0);
static FREED: AtomicUsize = AtomicUsize::new(0);
static NULLS: AtomicUsize = AtomicUsize::new(0);
// wasm pages are one-way, so the worst moment an isolate ever had is what it is charged for
// from then on: the high-water, not the current live bytes, is the number to optimise.
static PEAK: AtomicUsize = AtomicUsize::new(0);
static PEAK_WINDOW: AtomicUsize = AtomicUsize::new(0);
// `min(PEAK_WINDOW, TRIGGER)`: above it an allocation takes the slow path, so the hot path
// checks peak and pressure with one load and one branch; writes to either resync it.
static NEXT_CHECK: AtomicUsize = AtomicUsize::new(0);
// `TRIGGER` is above `BUDGET`, so a dealloc under `BUDGET - STEP` can lower it again; every
// write to `TRIGGER` keeps it in sync.
static REARM: AtomicBool = AtomicBool::new(false);

struct SlabCell(UnsafeCell<Slabs>);

// SAFETY: wasm32 here has one thread, and no slab call reenters the allocator: pages come
// from `HEAP` directly, and the swap round runs before or after a slab call, not inside it.
unsafe impl Sync for SlabCell {}

static SLABS: SlabCell = SlabCell(UnsafeCell::new(Slabs::new()));

struct WasmPages;

impl PageSource for WasmPages {
    fn end_addr(&self) -> usize {
        core::arch::wasm32::memory_size(0) * WASM_PAGE
    }

    fn total_bytes(&self) -> usize {
        core::arch::wasm32::memory_size(0) * WASM_PAGE
    }

    // SAFETY: wasm32 is single-threaded and this allocator owns the end of linear memory.
    // A failed grow returns usize::MAX and leaves memory unchanged.
    #[inline(never)]
    unsafe fn grow(&mut self, pages: usize) -> *mut u8 {
        let old = core::arch::wasm32::memory_size(0);
        if core::arch::wasm32::memory_grow(0, pages) == usize::MAX {
            return std::ptr::null_mut();
        }
        #[cfg(target_arch = "wasm32")]
        notes::set_base(old * WASM_PAGE);
        (old * WASM_PAGE) as *mut u8
    }
}

struct HeapCell(UnsafeCell<TalcHeap<WasmPages>>);

// SAFETY: wasm32 has one thread and allocator calls do not reenter the heap.
// The swap round runs before or after an allocation, never inside it.
unsafe impl Sync for HeapCell {}

static HEAP: HeapCell = HeapCell(UnsafeCell::new(TalcHeap::new(WasmPages)));

#[cold]
#[inline(never)]
// SAFETY: called on the single wasm32 thread between allocator operations.
// The heap is not reentered by slab page allocation.
unsafe fn alloc_slab_chunk(bytes: usize) -> *mut u8 {
    // SAFETY: `HEAP` is the single allocator instance and is not borrowed elsewhere.
    // The returned chunk stays live until this allocator is torn down.
    unsafe { (*HEAP.0.get()).alloc(chunk_layout(bytes), false) }
}

// The heap fallback is cold next to the slab pop/push, keeping alloc and dealloc small.
// Both are inlined into the out-of-line GlobalAlloc methods, never into hot callers.
#[cold]
#[inline(never)]
// SAFETY: `layout` is a valid nonzero layout from the GlobalAlloc caller.
// The heap is the single allocator instance and is not reentered here.
unsafe fn system_alloc(layout: Layout, zeroed: bool) -> *mut u8 {
    // SAFETY: `HEAP` is the single allocator instance and is not borrowed elsewhere.
    // The returned pointer is live for `layout` and is freed with the same layout.
    unsafe { (*HEAP.0.get()).alloc(layout, zeroed) }
}

#[cold]
#[inline(never)]
// SAFETY: `ptr` came from the heap with `layout` and is still live.
// The heap is the single allocator instance and is not reentered here.
unsafe fn system_dealloc(ptr: *mut u8, layout: Layout) {
    // SAFETY: `HEAP` is the single allocator instance and is not borrowed elsewhere.
    // The block is live and is freed once with the layout it was allocated with.
    unsafe { (*HEAP.0.get()).dealloc(ptr, layout) };
}

#[cold]
#[inline(never)]
// SAFETY: `ptr` came from the heap with `layout` and the caller upholds realloc.
// The heap is the single allocator instance and is not reentered here.
unsafe fn system_realloc(ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
    // SAFETY: `HEAP` is the single allocator instance and is not borrowed elsewhere.
    // On failure `ptr` stays live and the caller retries after a swap round.
    unsafe { (*HEAP.0.get()).realloc(ptr, layout, new_size) }
}

// SAFETY: `layout` has a nonzero size.
// Small layouts come from slabs, all others from the heap, so dealloc finds them again.
#[inline(always)]
unsafe fn raw_alloc(layout: Layout, zeroed: bool) -> *mut u8 {
    match class_of(layout) {
        Some(class) => {
            // SAFETY: single-threaded and not reentrant (see `SlabCell`).
            // Slab chunks come from the heap through `alloc_slab_chunk`.
            let slot = unsafe { (*SLABS.0.get()).alloc_with(class, alloc_slab_chunk) };
            #[cfg(target_arch = "wasm32")]
            notes::small(if slot.is_null() { 0 } else { layout.size() }, 0);
            if zeroed && !slot.is_null() {
                // SAFETY: the slot holds at least `layout.size()` bytes.
                // Zeroing the freshly allocated slot does not overlap any other slot.
                unsafe {
                    slot.write_bytes(0, layout.size());
                }
            }
            slot
        }
        // SAFETY: the caller's contract is the heap's allocation contract.
        // `HEAP` is the single allocator instance and is not borrowed elsewhere.
        None => unsafe { system_alloc(layout, zeroed) },
    }
}

// SAFETY: `ptr` is live and came from `raw_alloc` or `raw_realloc` with `layout`.
// The layout alone picks the same source that allocated the block.
#[inline(always)]
unsafe fn raw_dealloc(ptr: *mut u8, layout: Layout) {
    if is_small(layout) {
        #[cfg(target_arch = "wasm32")]
        notes::small(0, layout.size());
        // SAFETY: the same layout picked the same class when `ptr` was allocated.
        // The slab is exclusively borrowed on this single thread.
        unsafe {
            (*SLABS.0.get()).dealloc(ptr, layout);
        }
    } else {
        // SAFETY: the layout came from the heap when `ptr` was allocated.
        // `HEAP` is the single allocator instance and is not borrowed elsewhere.
        unsafe { system_dealloc(ptr, layout) };
    }
}

// SAFETY: `GlobalAlloc::realloc`'s contract, with `ptr` from `raw_alloc` or `raw_realloc`.
// Null leaves `ptr` allocated as it was.
#[inline(always)]
unsafe fn raw_realloc(ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
    // SAFETY: the caller guarantees `new_size` rounded to `layout.align()` does not overflow.
    let new_layout = Layout::from_size_align_unchecked(new_size, layout.align());
    match (class_of(layout), class_of(new_layout)) {
        (Some(old), Some(new)) if old == new => {
            #[cfg(target_arch = "wasm32")]
            notes::small(new_size, layout.size());
            ptr
        }
        // SAFETY: both layouts are the heap's, so this is the heap's realloc contract.
        // `HEAP` is the single allocator instance and is not borrowed elsewhere.
        (None, None) => unsafe { system_realloc(ptr, layout, new_size) },
        // SAFETY: `ptr` and `layout` are live, and the move preserves the contract.
        // The new layout is the same alignment and holds `new_size` bytes.
        _ => unsafe { realloc_move(ptr, layout, new_layout, new_size) },
    }
}

// SAFETY: `ptr` is live with `layout`; `new_layout` has nonzero size and holds `new_size`.
// Out of line so realloc fast paths do not carry the slab and heap copy in their frame.
#[inline(never)]
unsafe fn realloc_move(
    ptr: *mut u8,
    layout: Layout,
    new_layout: Layout,
    new_size: usize,
) -> *mut u8 {
    // SAFETY: `new_layout` has nonzero size by `realloc`'s contract.
    // The returned block is live and is freed here if the copy succeeds.
    let moved = unsafe { raw_alloc(new_layout, false) };
    if !moved.is_null() {
        // SAFETY: distinct live blocks, each holding at least the bytes copied.
        // The copy runs before the old block is freed.
        unsafe {
            std::ptr::copy_nonoverlapping(ptr, moved, layout.size().min(new_size));
        }
        // SAFETY: `ptr` is still live with `layout` and is freed once here.
        // The caller receives `moved` as the new block.
        unsafe {
            raw_dealloc(ptr, layout);
        }
    }
    moved
}

// Its methods stay out of line: inlined under LTO, the slab branches made wasm32 LLVM's
// CFGStackify crash on an unrelated large function; the cold slow paths stay out of line.
pub struct SwapAlloc;

// SAFETY: every method forwards to `raw_*` with the arguments it was given, serving each
// layout from slabs or the heap; the counters and the hook are side work.
unsafe impl GlobalAlloc for SwapAlloc {
    #[inline(never)]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `alloc`'s contract for `layout`.
        // The allocation comes from slabs or the heap according to its layout.
        unsafe { allocate(layout, false) }
    }

    #[inline(never)]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `alloc_zeroed`'s contract for `layout`.
        // The allocation comes from slabs or the heap according to its layout.
        unsafe { allocate(layout, true) }
    }

    #[inline(never)]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from this allocator with `layout`.
        // The layout picks the same source that allocated the block.
        unsafe {
            raw_dealloc(ptr, layout);
        }
        let live = LIVE.load(Relaxed).wrapping_sub(layout.size());
        LIVE.store(live, Relaxed);
        if REARM.load(Relaxed) {
            released_budget_slow(live);
        }
    }

    #[inline(never)]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let grows = new_size.saturating_sub(layout.size());
        if grows > 0 && LIVE.load(Relaxed).saturating_add(grows) > NEXT_CHECK.load(Relaxed) {
            pressure_slow(grows);
        }
        // SAFETY: `ptr` came from this allocator with `layout`, and the caller upholds
        // `realloc`'s contract for `new_size`.
        let mut moved = unsafe { raw_realloc(ptr, layout, new_size) };
        if moved.is_null() {
            // SAFETY: a failed realloc leaves `ptr` allocated as it was.
            // The retry runs after a swap round and uses the same contract.
            moved = unsafe { realloc_retry(ptr, layout, new_size, grows) };
        }
        #[cfg(target_arch = "wasm32")]
        if !moved.is_null() && grows > 0 {
            notes::grown([layout.size(), new_size, 0, usize::from(moved != ptr)]);
        }
        if moved.is_null() {
            NULLS.fetch_add(1, Relaxed);
        } else if moved == ptr
            || ((moved as usize) >= (ptr as usize)
                && (moved as usize) < (ptr as usize).saturating_add(layout.size()))
        {
            let live = LIVE
                .load(Relaxed)
                .wrapping_sub(layout.size())
                .wrapping_add(new_size);
            LIVE.store(live, Relaxed);
            record_peak(live);
            if REARM.load(Relaxed) {
                released_budget_slow(live);
            }
        } else {
            let peak_live = LIVE.load(Relaxed).wrapping_add(new_size);
            record_peak(peak_live);
            let live = peak_live.wrapping_sub(layout.size());
            LIVE.store(live, Relaxed);
            if REARM.load(Relaxed) {
                released_budget_slow(live);
            }
        }
        moved
    }
}

// Inlined into the out-of-line `alloc` methods: one `raw_alloc` call site and no closure.
// The fast path does one gauge update and one threshold check; slow paths stay out of line.
#[inline(always)]
unsafe fn allocate(layout: Layout, zeroed: bool) -> *mut u8 {
    let size = layout.size();
    let live = LIVE.load(Relaxed).wrapping_add(size);
    if live > NEXT_CHECK.load(Relaxed) {
        // SAFETY: the caller upholds the allocation contract for `layout`.
        // The slow path allocates the same layout and records its peak.
        return unsafe { alloc_checked_slow(layout, zeroed, size) };
    }
    // SAFETY: the caller upholds the allocation contract for `layout`.
    // The returned pointer is live or null, in which case the slow path retries.
    let ptr = unsafe { raw_alloc(layout, zeroed) };
    if ptr.is_null() {
        // SAFETY: the caller upholds the allocation contract for `layout`.
        // The slow path retries after a swap round and records the result.
        return unsafe { alloc_slow(layout, zeroed) };
    }
    LIVE.store(live, Relaxed);
    ptr
}

// SAFETY: the caller upholds the allocation contract for `layout`; `allocate` found the new
// live total above `NEXT_CHECK`, so pressure is due or it is a new window peak.
#[cold]
#[inline(never)]
unsafe fn alloc_checked_slow(layout: Layout, zeroed: bool, size: usize) -> *mut u8 {
    pressure_slow(size);
    // SAFETY: the caller upholds the allocation contract for `layout`.
    // The returned pointer is live or null, in which case the slow path retries.
    let ptr = unsafe { raw_alloc(layout, zeroed) };
    if ptr.is_null() {
        // SAFETY: the caller upholds the allocation contract for `layout`.
        // The slow path retries after a swap round and records the result.
        return unsafe { alloc_slow(layout, zeroed) };
    }
    let live = LIVE.load(Relaxed).wrapping_add(size);
    LIVE.store(live, Relaxed);
    record_peak(live);
    ptr
}

// SAFETY: the caller upholds the allocation contract for `layout`; the first attempt already
// returned null, so no block was handed out.
#[cold]
#[inline(never)]
unsafe fn alloc_slow(layout: Layout, zeroed: bool) -> *mut u8 {
    let size = layout.size();
    let ptr = if round(size) {
        // SAFETY: the caller upholds the allocation contract for `layout`.
        // The retry happens after a swap round freed memory for this layout.
        unsafe { raw_alloc(layout, zeroed) }
    } else {
        std::ptr::null_mut()
    };
    if ptr.is_null() {
        NULLS.fetch_add(1, Relaxed);
    } else {
        let live = LIVE.load(Relaxed).wrapping_add(size);
        LIVE.store(live, Relaxed);
        record_peak(live);
    }
    ptr
}

// SAFETY: `ptr` is live with `layout`, `new_size` upholds `realloc`'s contract, and the first
// attempt returned null, so `ptr` is still allocated as it was.
#[cold]
#[inline(never)]
unsafe fn realloc_retry(ptr: *mut u8, layout: Layout, new_size: usize, grows: usize) -> *mut u8 {
    if !round(grows) {
        return std::ptr::null_mut();
    }
    // SAFETY: `ptr` is still live with `layout` and the caller upholds realloc.
    // The retry happens after a swap round freed memory for the new size.
    unsafe { raw_realloc(ptr, layout, new_size) }
}

#[cold]
#[inline(never)]
fn pressure_slow(size: usize) {
    let trigger = TRIGGER.load(Relaxed);
    if trigger != usize::MAX && LIVE.load(Relaxed).saturating_add(size) > trigger {
        round(size);
    }
}

#[inline(always)]
fn record_peak(live: usize) {
    // One thread, so a load and a rarely-taken store replace two read-modify-writes.
    // PEAK_WINDOW <= PEAK always, so a new window peak covers a new lifetime peak.
    if live > PEAK_WINDOW.load(Relaxed) {
        record_peak_slow(live);
    }
}

#[cold]
#[inline(never)]
fn record_peak_slow(live: usize) {
    PEAK_WINDOW.store(live, Relaxed);
    if live > PEAK.load(Relaxed) {
        PEAK.store(live, Relaxed);
    }
    sync_next_check();
}

#[inline]
fn sync_next_check() {
    NEXT_CHECK.store(
        PEAK_WINDOW.load(Relaxed).min(TRIGGER.load(Relaxed)),
        Relaxed,
    );
}

#[cold]
#[inline(never)]
fn released_budget_slow(live: usize) {
    let budget = BUDGET.load(Relaxed);
    // Back under the budget by a step: the next crossing of it gets a round of its own, but
    // hovering at it does not run one per allocation. With the budget off both stay usize::MAX.
    if budget != usize::MAX && live.saturating_add(STEP) < budget && TRIGGER.load(Relaxed) != budget
    {
        TRIGGER.store(budget, Relaxed);
        REARM.store(false, Relaxed);
        sync_next_check();
    }
}

// Runs the hook once, outside the allocator so it may free, and never inside itself.
// What a round allocates goes straight through. Returns whether it freed bytes for a retry.
#[cold]
#[inline(never)]
fn round(size: usize) -> bool {
    let hook = HOOK.load(Relaxed);
    if hook.is_null() || IN_ROUND.swap(true, Relaxed) {
        return false;
    }
    // SAFETY: HOOK only ever holds a `fn() -> usize` or null, both stored by `set_hook`, and
    // null returned above.
    let hook: fn() -> usize = unsafe { std::mem::transmute::<*mut (), fn() -> usize>(hook) };
    let before = LIVE.load(Relaxed);
    let freed = std::panic::catch_unwind(hook).unwrap_or(0); // an allocator must not unwind
    let after = LIVE.load(Relaxed);
    ROUNDS.fetch_add(1, Relaxed);
    FREED.fetch_add(before.saturating_sub(after), Relaxed);
    let budget = BUDGET.load(Relaxed);
    if after.saturating_add(size) <= budget {
        RESCUED.fetch_add(1, Relaxed);
        TRIGGER.store(budget, Relaxed);
        REARM.store(false, Relaxed);
    } else {
        TRIGGER.store(after.saturating_add(size).saturating_add(STEP), Relaxed);
        REARM.store(true, Relaxed);
    }
    sync_next_check();
    IN_ROUND.store(false, Relaxed);
    freed > 0
}

/// What memory pressure calls: Wind's forced swap round once a code store is installed,
/// else nothing.
pub fn set_hook(hook: Option<fn() -> usize>) {
    HOOK.store(hook.map_or(std::ptr::null_mut(), |f| f as *mut ()), Relaxed);
}

/// Bytes of wasm linear memory this instance holds, which only ever grows: the pages behind
/// a freed allocation stay charged to the isolate.
pub fn wasm_memory_bytes() -> usize {
    core::arch::wasm32::memory_size(0) * 65536
}

/// Live bytes past which an allocation first runs a swap round; usize::MAX turns it off.
/// Set under the current live bytes, the next allocation runs one.
pub fn set_budget(bytes: usize) {
    BUDGET.store(bytes, Relaxed);
    TRIGGER.store(bytes, Relaxed);
    REARM.store(false, Relaxed);
    sync_next_check();
}

/// Starts a new diagnostic peak window without changing the lifetime high-water mark.
pub fn reset_peak_window() {
    PEAK_WINDOW.store(LIVE.load(Relaxed), Relaxed);
    sync_next_check();
}

#[inline(never)]
fn push_stat(out: &mut String, name: &str, value: i64) {
    use core::fmt::Write as _;
    if out.len() > 1 {
        out.push(',');
    }
    let _ = write!(out, "\"{name}\":{value}");
}

/// The allocator's gauges as JSON, for Kitesurf.getMemoryStats (`bridge.swapAlloc`): live
/// bytes, the budget (-1 when off), and what the rounds it ran did.
#[inline(never)]
pub fn stats_json() -> String {
    let budget = BUDGET.load(Relaxed);
    // SAFETY: a read between allocator calls on the one thread.
    let slab_page_bytes = unsafe { (*SLABS.0.get()).page_bytes() } as i64;
    // Written field by field rather than as one wide format!: that macro expands to enough IR
    // to overflow LLVM's function pass manager at codegen-units=1.
    let mut out = String::with_capacity(256);
    out.push('{');
    push_stat(&mut out, "liveBytes", LIVE.load(Relaxed) as i64);
    push_stat(
        &mut out,
        "budgetBytes",
        if budget == usize::MAX {
            -1
        } else {
            budget as i64
        },
    );
    push_stat(&mut out, "rounds", ROUNDS.load(Relaxed) as i64);
    push_stat(&mut out, "rescued", RESCUED.load(Relaxed) as i64);
    push_stat(&mut out, "freedBytes", FREED.load(Relaxed) as i64);
    push_stat(&mut out, "failedAllocs", NULLS.load(Relaxed) as i64);
    push_stat(&mut out, "peakLiveBytes", PEAK_WINDOW.load(Relaxed) as i64);
    push_stat(&mut out, "lifetimePeakLiveBytes", PEAK.load(Relaxed) as i64);
    push_stat(&mut out, "wasmBytes", wasm_memory_bytes() as i64);
    push_stat(&mut out, "slabPageBytes", slab_page_bytes);
    let (promotions, slides, slide_bytes, fallbacks, fallback_max) =
        crate::talc_heap::memory_stats();
    push_stat(&mut out, "cellPromotions", promotions as i64);
    push_stat(&mut out, "cellSlides", slides as i64);
    push_stat(&mut out, "cellSlideBytes", slide_bytes as i64);
    push_stat(&mut out, "cellFallbacks", fallbacks as i64);
    push_stat(&mut out, "cellFallbackMaxBytes", fallback_max as i64);
    // The profiler already requests these gauges twice per page, before its isolate is retired.
    // Capture the gauges before allocating the timing payload for the same reply.
    #[cfg(hotpath_wasm)]
    {
        out.push_str(",\"hotpath\":");
        out.push_str(&hotpath::drain());
    }
    #[cfg(target_arch = "wasm32")]
    notes::emit_report();
    out.push('}');
    out
}
pub(crate) fn try_alloc_zeroed_vec(len: usize) -> Option<Vec<u8>> {
    if len == 0 {
        return Some(Vec::new());
    }
    let layout = Layout::from_size_align(len, 1).ok()?;
    // SAFETY: `layout` has nonzero size and alignment 1; `alloc_zeroed` returns null or a
    // zero-initialized global-allocator block matching `Vec<u8>`'s deallocation layout.
    let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `ptr` came from the global allocator with `Layout::from_size_align(len, 1)`
    // and every byte in `0..len` is initialized to zero.
    Some(unsafe { Vec::from_raw_parts(ptr, len, len) })
}

/// What only the allocator can tell about the memory of Wind. The harness copies this file into
/// its own crate, so the line gets printed without a change of the scripts that run it.
#[cfg(target_arch = "wasm32")]
mod notes {
    use super::*;
    use wasm_bindgen::prelude::*;
    use wind::vm::memory::{Block, Gauges, install, report};

    static BASE: AtomicUsize = AtomicUsize::new(0);
    static SMALL: AtomicUsize = AtomicUsize::new(0);
    static BLOCK: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
    static LARGEST: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
    static REPORTED: AtomicBool = AtomicBool::new(false);

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(js_namespace = console)]
        fn log(text: &str);
    }

    /// The heap begins where the memory ended before it grew for the first time. Below that are the
    /// constants and the stack.
    pub(super) fn set_base(end: usize) {
        let _ = BASE.compare_exchange(0, end, Relaxed, Relaxed);
    }

    pub(super) fn small(added: usize, removed: usize) {
        let bytes = SMALL.load(Relaxed).wrapping_add(added);
        SMALL.store(bytes.wrapping_sub(removed), Relaxed);
    }

    /// Old size, new size, reserved size and if it moved. Only `realloc` leads here, so a hash
    /// table that grows is missing: it asks for a new block and frees the old one.
    pub(super) fn grown(block: [usize; 4]) {
        for largest in [&BLOCK, &LARGEST] {
            if block[1] > largest[1].load(Relaxed) {
                largest
                    .iter()
                    .zip(block)
                    .for_each(|(cell, value)| cell.store(value, Relaxed));
            }
        }
    }

    fn read(block: &[AtomicUsize; 4]) -> Block {
        let [old, new, reserved, moved] = block.each_ref().map(|cell| cell.load(Relaxed));
        Block {
            old,
            new,
            reserved,
            moved: moved != 0,
        }
    }

    fn gauges(start_over: bool) -> Gauges {
        // SAFETY: a read between allocator calls on the one thread.
        // Nothing keeps a reference to the slabs or heap across calls.
        let (slab_pages, slab_unused_chunk, slab_active_pages, layout) = unsafe {
            (
                (*SLABS.0.get()).page_bytes(),
                (*SLABS.0.get()).unused_chunk_bytes(),
                (*SLABS.0.get()).active_pages(),
                (*HEAP.0.get()).layout_stats(),
            )
        };
        let slab_live = SMALL.load(Relaxed);
        let (top_size, top_gap, hi_span, top_at_end) = layout;
        let gauges = Gauges {
            wasm: wasm_memory_bytes(),
            fixed: BASE.load(Relaxed),
            live: LIVE.load(Relaxed),
            slab_pages,
            slab_live,
            slab_free: slab_pages.saturating_sub(slab_live),
            slab_unused_chunk,
            slab_active_pages,
            top_size,
            top_gap,
            hi_span,
            top_at_end,
            block: read(&BLOCK),
            largest: read(&LARGEST),
        };
        if start_over {
            BLOCK.iter().for_each(|cell| cell.store(0, Relaxed));
        }
        gauges
    }

    #[wasm_bindgen(start)]
    pub fn install_memory_notes() {
        install(gauges);
    }

    pub(super) fn emit_report() {
        if !REPORTED.swap(true, Relaxed) {
            for line in report().lines() {
                if !line.is_empty() {
                    log(line);
                }
            }
        }
    }
}
