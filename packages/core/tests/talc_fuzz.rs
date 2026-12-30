// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
// Copyright (c) 2023 Shaun Beautement.
// SPDX-License-Identifier: MIT

//! Randomized allocator harness adapted from SFBdragon/talc (`a7a0516ca`, `fuzz_talc.rs`).
//! Checks block non-overlap, byte retention, and that bounded search matches a full walk.

use std::alloc::Layout;
use std::cmp::Ordering;
use std::ptr::NonNull;
use talc::{ErrOnOom, Span, Talc};

const WORD_SIZE: usize = core::mem::size_of::<usize>();
const FOCUS_ALIGN_BITS: [u8; 4] = [2, 3, 4, 6];

#[derive(Clone, Copy, Debug)]
enum Action {
    Alloc {
        size: u16,
        align_bit: u8,
    },
    Dealloc {
        index: u8,
    },
    Realloc {
        index: u8,
        new_size: u16,
    },
    Claim {
        offset: u16,
        size: u16,
        capacity: u16,
    },
    Extend {
        index: u8,
        low: u16,
        high: u16,
    },
    Truncate {
        index: u8,
        low: u16,
        high: u16,
    },
}

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn range(&mut self, bound: usize) -> usize {
        assert!(bound > 0);
        (self.next_u64() % bound as u64) as usize
    }
}

struct LiveAlloc {
    ptr: NonNull<u8>,
    layout: Layout,
    fill: u8,
}

fn verify_content(alloc: &LiveAlloc) {
    let bytes = unsafe { core::slice::from_raw_parts(alloc.ptr.as_ptr(), alloc.layout.size()) };
    assert!(
        bytes.iter().all(|&byte| byte == alloc.fill),
        "allocation content changed"
    );
}

fn assert_disjoint_and_in_heaps(
    ptr: NonNull<u8>,
    layout: Layout,
    heaps: &[(*mut u8, Layout, Span)],
    allocations: &[LiveAlloc],
    skip: Option<usize>,
) {
    assert_eq!((ptr.as_ptr() as usize) & (layout.align() - 1), 0);
    let span = Span::from_base_size(ptr.as_ptr(), layout.size());
    assert!(
        heaps.iter().any(|(_, _, heap)| heap.contains_span(span)),
        "allocation is outside every heap"
    );
    for (i, live) in allocations.iter().enumerate() {
        if Some(i) == skip {
            continue;
        }
        let live_span = Span::from_base_size(live.ptr.as_ptr(), live.layout.size());
        assert!(
            !span.overlaps(live_span),
            "allocation overlaps live block {i}"
        );
    }
}

fn consume_unfit_chunk(
    talc: &mut Talc<ErrOnOom>,
    ptr: NonNull<u8>,
    mut cur: Layout,
    limit: usize,
) -> Layout {
    if limit <= cur.size() + 64 {
        return cur;
    }
    if unsafe { talc.grow_in_place(ptr, cur, cur.size() + 64) }.is_err() {
        return cur;
    }
    cur = Layout::from_size_align(cur.size() + 64, 1).unwrap();
    let mut lo = cur.size();
    let mut hi = limit;
    while hi - lo > 64 {
        let mid = lo + (hi - lo) / 2;
        if unsafe { talc.grow_in_place(ptr, cur, mid) }.is_ok() {
            cur = Layout::from_size_align(mid, 1).unwrap();
            lo = mid;
        } else {
            hi = mid;
        }
    }
    cur
}

fn probe_chunk_fits(
    talc: &mut Talc<ErrOnOom>,
    ptr: NonNull<u8>,
    cur: Layout,
    layout: Layout,
) -> (bool, Layout, Option<usize>) {
    let base = ptr.as_ptr() as usize;
    let align_mask = layout.align() - 1;
    let aligned = base.checked_add(align_mask).map(|v| v & !align_mask);
    let needed = aligned.and_then(|a| (a - base).checked_add(layout.size()));
    if let Some(needed) = needed {
        if needed <= cur.size() {
            return (true, cur, Some(needed));
        }
        if unsafe { talc.grow_in_place(ptr, cur, needed) }.is_ok() {
            return (
                true,
                Layout::from_size_align(needed, 1).unwrap(),
                Some(needed),
            );
        }
    }
    (false, cur, needed)
}

fn assert_no_fitting_free_chunk(
    talc: &mut Talc<ErrOnOom>,
    layout: Layout,
    heaps: &[(*mut u8, Layout, Span)],
    allocations: &[LiveAlloc],
) {
    let total_heap = heaps.iter().map(|(_, _, span)| span.size()).sum::<usize>();
    let total_live = allocations.iter().map(|a| a.layout.size()).sum::<usize>();
    if total_heap.saturating_sub(total_live) < layout.size().saturating_add(WORD_SIZE) {
        return;
    }
    let probe_size = if layout.align() > WORD_SIZE {
        layout.size()
    } else {
        1
    };
    let probe_layout = Layout::from_size_align(probe_size, 1).unwrap();
    let mut drained = Vec::new();
    let mut found_fit = None;
    while let Ok(ptr) = unsafe { talc.malloc(probe_layout) } {
        let (fits, cur, needed) = probe_chunk_fits(talc, ptr, probe_layout, layout);
        if fits {
            found_fit = Some((ptr.as_ptr() as usize, needed.unwrap()));
            drained.push((ptr, cur));
            break;
        }
        let cur = match needed {
            Some(limit) => consume_unfit_chunk(talc, ptr, cur, limit),
            None => cur,
        };
        drained.push((ptr, cur));
    }
    for (ptr, layout) in drained {
        unsafe { talc.free(ptr, layout) };
    }
    if let Some((base, needed)) = found_fit {
        panic!(
            "malloc({layout:?}) failed even though free chunk at {base:#x} fits \
             (needed {needed} bytes)"
        );
    }
}

fn step_alloc(
    talc: &mut Talc<ErrOnOom>,
    heaps: &[(*mut u8, Layout, Span)],
    allocations: &mut Vec<LiveAlloc>,
    size: u16,
    align_bit: u8,
) {
    if size == 0 || align_bit > 12 {
        return;
    }
    let layout = Layout::from_size_align(size as usize, 1usize << align_bit).unwrap();
    match unsafe { talc.malloc(layout) } {
        Ok(ptr) => {
            assert_disjoint_and_in_heaps(ptr, layout, heaps, allocations, None);
            let fill = (allocations.len() as u8)
                .wrapping_mul(31)
                .wrapping_add(size as u8);
            unsafe { core::ptr::write_bytes(ptr.as_ptr(), fill, layout.size()) };
            allocations.push(LiveAlloc { ptr, layout, fill });
        }
        Err(()) => assert_no_fitting_free_chunk(talc, layout, heaps, allocations),
    }
}

fn step_dealloc(talc: &mut Talc<ErrOnOom>, allocations: &mut Vec<LiveAlloc>, index: u8) {
    let index = index as usize;
    if index >= allocations.len() {
        return;
    }
    let ptr = allocations[index].ptr;
    let layout = allocations[index].layout;
    verify_content(&allocations[index]);
    unsafe { talc.free(ptr, layout) };
    allocations.swap_remove(index);
}

fn step_realloc(
    talc: &mut Talc<ErrOnOom>,
    heaps: &[(*mut u8, Layout, Span)],
    allocations: &mut [LiveAlloc],
    index: u8,
    new_size: u16,
) {
    let index = index as usize;
    if index >= allocations.len() || new_size == 0 {
        return;
    }
    verify_content(&allocations[index]);
    let ptr = allocations[index].ptr;
    let old = allocations[index].layout;
    let fill = allocations[index].fill;
    let new_size = new_size as usize;
    match new_size.cmp(&old.size()) {
        Ordering::Greater => {
            let new_layout = Layout::from_size_align(new_size, old.align()).unwrap();
            match unsafe { talc.grow(ptr, old, new_size) } {
                Ok(new_ptr) => {
                    assert_disjoint_and_in_heaps(
                        new_ptr,
                        new_layout,
                        heaps,
                        allocations,
                        Some(index),
                    );
                    let bytes =
                        unsafe { core::slice::from_raw_parts(new_ptr.as_ptr(), old.size()) };
                    assert!(
                        bytes.iter().all(|&byte| byte == fill),
                        "grow changed allocation bytes"
                    );
                    unsafe {
                        core::ptr::write_bytes(
                            new_ptr.as_ptr().add(old.size()),
                            fill,
                            new_size - old.size(),
                        );
                    }
                    allocations[index] = LiveAlloc {
                        ptr: new_ptr,
                        layout: new_layout,
                        fill,
                    };
                }
                Err(()) => {
                    verify_content(&allocations[index]);
                    assert_no_fitting_free_chunk(talc, new_layout, heaps, allocations);
                }
            }
        }
        Ordering::Less => {
            let new_layout = Layout::from_size_align(new_size, old.align()).unwrap();
            unsafe { talc.shrink(ptr, old, new_size) };
            allocations[index].layout = new_layout;
            verify_content(&allocations[index]);
        }
        Ordering::Equal => {}
    }
}

fn step_claim(
    talc: &mut Talc<ErrOnOom>,
    heaps: &mut Vec<(*mut u8, Layout, Span)>,
    offset: u16,
    size: u16,
    capacity: u16,
) {
    if capacity == 0 {
        return;
    }
    let capacity = capacity as usize;
    let mem_layout = Layout::from_size_align(capacity, 1).unwrap();
    let mem = unsafe { std::alloc::alloc(mem_layout) };
    assert!(!mem.is_null(), "claim backing allocation failed");
    let len = (size as usize).min(capacity);
    let slack = capacity - len;
    let off = if slack == 0 {
        0
    } else {
        offset as usize % (slack + 1)
    };
    let heap = Span::from_base_size(mem, capacity).truncate(off, slack - off);
    match unsafe { talc.claim(heap) } {
        Ok(heap) => heaps.push((mem, mem_layout, heap)),
        Err(()) => unsafe { std::alloc::dealloc(mem, mem_layout) },
    }
}

fn step_extend(
    talc: &mut Talc<ErrOnOom>,
    heaps: &mut [(*mut u8, Layout, Span)],
    index: u8,
    low: u16,
    high: u16,
) {
    let index = index as usize;
    if index >= heaps.len() {
        return;
    }
    let (mem, mem_layout, old_heap) = heaps[index];
    let (old_base, old_acme) = old_heap.get_base_acme().unwrap();
    let low = (low as usize).min(old_base as usize - mem as usize);
    let high = (high as usize).min((mem as usize + mem_layout.size()) - old_acme as usize);
    let req_heap = old_heap
        .extend(low, high)
        .fit_within(Span::from_base_size(mem, mem_layout.size()));
    let new_heap = unsafe { talc.extend(old_heap, req_heap) };
    heaps[index].2 = new_heap;
}

fn step_truncate(
    talc: &mut Talc<ErrOnOom>,
    heaps: &mut Vec<(*mut u8, Layout, Span)>,
    index: u8,
    low: u16,
    high: u16,
) {
    let index = index as usize;
    if index >= heaps.len() {
        return;
    }
    let (_, _, old_heap) = heaps[index];
    let req_heap = old_heap
        .truncate(low as usize, high as usize)
        .fit_over(unsafe { talc.get_allocated_span(old_heap) });
    let new_heap = unsafe { talc.truncate(old_heap, req_heap) };
    if new_heap.is_empty() {
        let (mem, mem_layout, _) = heaps.swap_remove(index);
        unsafe { std::alloc::dealloc(mem, mem_layout) };
    } else {
        heaps[index].2 = new_heap;
    }
}

fn panic_with_seed(seed: u64, payload: Box<dyn std::any::Any + Send>) -> ! {
    let message = if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "unknown panic".to_string()
    };
    panic!("seed {seed}: {message}");
}

fn run_actions(seed: u64, actions: &[Action]) {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut talc = Talc::new(ErrOnOom);
        let mut heaps: Vec<(*mut u8, Layout, Span)> = Vec::new();
        let mut allocations: Vec<LiveAlloc> = Vec::new();
        for action in actions {
            match *action {
                Action::Alloc { size, align_bit } => {
                    step_alloc(&mut talc, &heaps, &mut allocations, size, align_bit);
                }
                Action::Dealloc { index } => {
                    step_dealloc(&mut talc, &mut allocations, index);
                }
                Action::Realloc { index, new_size } => {
                    step_realloc(&mut talc, &heaps, &mut allocations, index, new_size);
                }
                Action::Claim {
                    offset,
                    size,
                    capacity,
                } => {
                    step_claim(&mut talc, &mut heaps, offset, size, capacity);
                }
                Action::Extend { index, low, high } => {
                    step_extend(&mut talc, &mut heaps, index, low, high);
                }
                Action::Truncate { index, low, high } => {
                    step_truncate(&mut talc, &mut heaps, index, low, high);
                }
            }
        }
        for alloc in allocations.drain(..) {
            verify_content(&alloc);
            unsafe { talc.free(alloc.ptr, alloc.layout) };
        }
        for (mem, mem_layout, _) in heaps.drain(..) {
            unsafe { std::alloc::dealloc(mem, mem_layout) };
        }
    }));
    if let Err(payload) = outcome {
        panic_with_seed(seed, payload);
    }
}

fn pick_align_bit(rng: &mut Rng, max_align_bit: u8, focus_only: bool) -> u8 {
    if focus_only || rng.range(5) < 4 {
        FOCUS_ALIGN_BITS[rng.range(FOCUS_ALIGN_BITS.len())]
    } else {
        rng.range(max_align_bit as usize + 1) as u8
    }
}

fn gen_alloc(rng: &mut Rng, max_size: usize, max_align_bit: u8, focus_only: bool) -> Action {
    Action::Alloc {
        size: rng.range(max_size + 1) as u16,
        align_bit: pick_align_bit(rng, max_align_bit, focus_only),
    }
}

fn gen_dealloc(rng: &mut Rng, max_index: usize) -> Action {
    Action::Dealloc {
        index: rng.range(max_index) as u8,
    }
}

fn gen_realloc(rng: &mut Rng, max_size: usize, max_index: usize) -> Action {
    Action::Realloc {
        index: rng.range(max_index) as u8,
        new_size: rng.range(max_size + 1) as u16,
    }
}

fn gen_claim(rng: &mut Rng, max_cap: usize) -> Action {
    Action::Claim {
        offset: rng.range(65_536) as u16,
        size: rng.range(max_cap + 1) as u16,
        capacity: rng.range(max_cap + 1) as u16,
    }
}

fn gen_extend(rng: &mut Rng, max_span: usize, max_index: usize) -> Action {
    Action::Extend {
        index: rng.range(max_index) as u8,
        low: rng.range(max_span + 1) as u16,
        high: rng.range(max_span + 1) as u16,
    }
}

fn gen_truncate(rng: &mut Rng, max_span: usize, max_index: usize) -> Action {
    Action::Truncate {
        index: rng.range(max_index) as u8,
        low: rng.range(max_span + 1) as u16,
        high: rng.range(max_span + 1) as u16,
    }
}

fn gen_broad_actions(
    rng: &mut Rng,
    count: usize,
    max_size: usize,
    max_cap: usize,
    max_align_bit: u8,
) -> Vec<Action> {
    let cap = (max_cap / 2).max(4096) as u16;
    let mut actions = Vec::with_capacity(count + 1);
    actions.push(Action::Claim {
        offset: 0,
        size: cap,
        capacity: cap,
    });
    for _ in 0..count {
        let action = match rng.range(100) {
            0..=39 => gen_alloc(rng, max_size, max_align_bit, false),
            40..=61 => gen_dealloc(rng, 256),
            62..=77 => gen_realloc(rng, max_size, 256),
            78..=83 => gen_claim(rng, max_cap),
            84..=91 => gen_extend(rng, max_cap, 64),
            _ => gen_truncate(rng, max_cap, 64),
        };
        actions.push(action);
    }
    actions
}

fn gen_fragmented_actions(
    rng: &mut Rng,
    base_size: u16,
    pairs: usize,
    tail_actions: usize,
) -> Vec<Action> {
    let mut actions = Vec::new();
    actions.push(Action::Claim {
        offset: 0,
        size: 14_000,
        capacity: 14_000,
    });
    let hi_a = rng.range(pairs);
    let mut hi_b = rng.range(pairs - 1);
    if hi_b >= hi_a {
        hi_b += 1;
    }
    for i in 0..pairs {
        let hole_size = if i == hi_a || i == hi_b {
            base_size + 8
        } else {
            base_size
        };
        actions.push(Action::Alloc {
            size: hole_size,
            align_bit: 0,
        });
        let pin_size = rng.range(40) as u16 + 1;
        actions.push(Action::Alloc {
            size: pin_size,
            align_bit: 0,
        });
    }
    actions.push(Action::Truncate {
        index: 0,
        low: 0,
        high: u16::MAX,
    });
    for i in (0..pairs).rev() {
        actions.push(Action::Dealloc {
            index: (2 * i) as u8,
        });
    }
    for align_bit in [6u8, 6, 4, 3, 2] {
        actions.push(Action::Alloc {
            size: base_size,
            align_bit,
        });
    }
    let max_size = base_size as usize * 2;
    for _ in 0..tail_actions {
        let action = match rng.range(100) {
            0..=39 => gen_alloc(rng, max_size, 6, true),
            40..=61 => gen_dealloc(rng, 64),
            62..=77 => gen_realloc(rng, max_size, 64),
            78..=88 => gen_extend(rng, max_size, 1),
            _ => gen_truncate(rng, max_size, 1),
        };
        actions.push(action);
    }
    actions
}

#[test]
fn talc_regression_seed_5eed_matches_full_search() {
    let seed = 0x5eed_0000_0000_0000u64;
    let mut rng = Rng(seed);
    let actions = gen_broad_actions(&mut rng, 120, 1024, 12_288, 9);
    run_actions(seed, &actions);
}

#[test]
fn talc_random_actions_match_full_search() {
    #[cfg(miri)]
    let (seeds, actions, max_size, max_cap, max_align_bit) =
        (2usize, 80usize, 1024usize, 12_288usize, 9u8);
    #[cfg(not(miri))]
    let (seeds, actions, max_size, max_cap, max_align_bit) =
        (200usize, 2000usize, 65_535usize, 65_535usize, 12u8);
    #[cfg(miri)]
    let base_seed = 0x5eed_0000_0000_0001u64;
    #[cfg(not(miri))]
    let base_seed = 0x5eed_0000_0000_0000u64;
    for i in 0..seeds {
        let seed = base_seed + i as u64;
        let mut rng = Rng(seed);
        let actions = gen_broad_actions(&mut rng, actions, max_size, max_cap, max_align_bit);
        run_actions(seed, &actions);
    }
}

#[test]
fn talc_fragmented_bins_match_full_search() {
    // Miri seeds are fixed so removing the second full pass fails on both targets.
    // Changing this array's length shifts Miri heap addresses and changes their behavior.
    #[cfg(miri)]
    let seeds = [0xf4a9_2391u64, 0xf4a9_224b, 0xf4a9_1c01];
    #[cfg(not(miri))]
    let seeds: Vec<u64> = (0..64u64).map(|i| 0xf4a9_0000u64 + i).collect();
    #[cfg(miri)]
    let (pairs, tail, base_sizes) = (26usize, 4usize, &[48u16, 64, 96][..]);
    #[cfg(not(miri))]
    let (pairs, tail, base_sizes) = (30usize, 120usize, &[32u16, 48, 64, 96, 128, 256, 512][..]);
    for (i, &seed) in seeds.iter().enumerate() {
        let base_size = base_sizes[i % base_sizes.len()];
        let mut rng = Rng(seed);
        let actions = gen_fragmented_actions(&mut rng, base_size, pairs, tail);
        run_actions(seed, &actions);
    }
}
