// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Generic `std` platform layer: OS thread-locals, `OnceLock`, `RandomState`,
//! doubling cell-table growth, no-op room requests, and scalar SIMD twins.

use core::hash::BuildHasher;
use core::sync::atomic::Ordering;
use std::collections::hash_map::RandomState;
use std::sync::{Mutex, OnceLock};
use alloc::vec::Vec;
use std::println;

use crate::value::Value;

use super::{CELL_TABLE, ROOM_NEW, ROOM_OLD, ROOM_PTR};

macro_rules! wind_local {
    ($($body:tt)*) => {
        std::thread_local! { $($body)* }
    };
}

pub(crate) use wind_local;

/// Write-once process-wide static backed by `std::sync::OnceLock`.
/// `new` matches the wasm32 bound so both targets enforce `Send + Sync`.
pub(crate) struct OnceSlot<T>(OnceLock<T>);

impl<T> OnceSlot<T> {
    pub(crate) const fn new() -> Self
    where
        T: Send + Sync,
    {
        Self(OnceLock::new())
    }

    #[inline(always)]
    pub(crate) fn get(&self) -> Option<&T> {
        self.0.get()
    }

    pub(crate) fn set(&self, value: T) -> Result<(), T> {
        self.0.set(value)
    }

    pub(crate) fn get_or_init(&self, f: impl FnOnce() -> T) -> &T {
        self.0.get_or_init(f)
    }
}

/// One value that every runtime of the process changes, whatever thread it runs on.
/// A panic while it was held leaves it usable, because each change is complete in itself.
pub(crate) struct SharedSlot<T>(Mutex<T>);

impl<T> SharedSlot<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self(Mutex::new(value))
    }

    pub(crate) fn with_mut<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        f(&mut self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()))
    }
}

/// Native stack budget for recursive walks. OS threads supply at least 2 MiB. Miri's addresses
/// tell no depth, so only the limit on nested calls holds there.
pub(crate) const STACK_BUDGET: usize = if cfg!(miri) {
    usize::MAX / 2
} else {
    1536 * 1024
};

/// Native hosts do not need V8 Wasm tier-up priming calls before execution.
/// Keeping the count zero lets `prime_interpreter` skip entering `run_u32`.
pub(crate) const PRIME_INTERPRETER_CALLS: u32 = 0;

pub(crate) fn default_hash_seed(s0: u64, s1: u64) -> u64 {
    let a = RandomState::new().hash_one(s0);
    let b = RandomState::new().hash_one(s1);
    crate::hash::splitmix64(a ^ b.rotate_left(31))
}

#[inline(always)]
pub(crate) const fn mum(a: u64, b: u64) -> u64 {
    crate::hash::mum_wide(a, b)
}

pub(crate) fn console_write_default(line: &str) {
    println!("{line}");
}

/// Returns the stored cell-table hint for allocator unit tests on native hosts.
/// Generic runtime heaps do not use top-of-memory promotion.
pub fn cell_table_hint() -> usize {
    CELL_TABLE.load(Ordering::Relaxed)
}

/// Generic targets do not promote the cell table to the top of memory, so
/// compiler scratch checks always see zero and fold away at compile time.
#[inline(always)]
pub(crate) fn cell_table_addr() -> usize {
    0
}

/// Returns and clears the pending `(ptr, old_bytes, new_bytes)` room request.
/// Generic runtime heaps never publish requests; allocator unit tests do.
pub fn take_room_request() -> Option<(usize, usize, usize)> {
    let new_bytes = ROOM_NEW.swap(0, Ordering::Relaxed);
    if new_bytes == 0 {
        return None;
    }
    let ptr = ROOM_PTR.load(Ordering::Relaxed);
    let old_bytes = ROOM_OLD.load(Ordering::Relaxed);
    Some((ptr, old_bytes, new_bytes))
}

#[inline(always)]
pub(crate) fn publish_cell_table(_cell_table_ptr: &mut usize, _ptr: usize) {}

#[inline(always)]
pub(crate) fn release_cell_table(_cell_table_ptr: &mut usize) {}

#[cfg(all(test, not(feature = "gc_zeal")))]
std::thread_local! {
    static FORCE_MOVE_CELLS: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

#[cfg(all(test, not(feature = "gc_zeal")))]
pub(crate) fn set_force_move_cells(enabled: bool) {
    FORCE_MOVE_CELLS.with(|flag| flag.set(enabled));
}

#[inline(always)]
pub(crate) fn make_room_in_cells(
    cells: &mut Vec<[u64; 2]>,
    cell_table_ptr: &mut usize,
    last_room_request: &mut (usize, usize),
    req: Option<(usize, usize, usize)>,
) {
    #[cfg(all(test, not(feature = "gc_zeal")))]
    {
        if let Some((ptr, _, new_bytes)) = req
            && FORCE_MOVE_CELLS.with(core::cell::Cell::get)
            && *last_room_request != (ptr, new_bytes)
        {
            *last_room_request = (ptr, new_bytes);
            let cap = cells.capacity() + crate::heap::PAGE_GRANULES as usize;
            let mut moved = Vec::with_capacity(cap);
            moved.extend_from_slice(cells);
            *cells = moved;
        }
    }
    let _ = (cells, cell_table_ptr, last_room_request, req);
}

#[inline(always)]
pub(crate) fn cell_table_growth(len: usize, additional: usize) -> usize {
    len.max(additional)
}

#[inline(always)]
fn lane_mask<const N: usize, T>(chunk: &[T; N], pred: impl Fn(&T) -> bool) -> u32 {
    let mut mask = 0;
    for (lane, value) in chunk.iter().enumerate() {
        if pred(value) {
            mask |= 1 << lane;
        }
    }
    mask
}

#[inline(always)]
pub(crate) fn u64_lane_mask4(chunk: &[Value; 4], target: u64) -> u32 {
    lane_mask(chunk, |value| value.to_bits() == target)
}

#[inline(always)]
pub(crate) fn u64_pair_mask2(chunk: &[Value; 2], a: u64, b: u64) -> u32 {
    lane_mask(chunk, |value| {
        let bits = value.to_bits();
        bits == a || bits == b
    })
}

#[inline(always)]
pub(crate) fn find_u64_pair_fwd(slice: &[Value], a: u64, b: u64) -> Option<usize> {
    slice.iter().position(|value| {
        let bits = value.to_bits();
        bits == a || bits == b
    })
}

#[inline(always)]
pub(crate) fn i32_lane_mask4(chunk: &[i32; 4], needle: i32) -> u32 {
    lane_mask(chunk, |value| *value == needle)
}

#[inline(always)]
pub(crate) fn f64_lane_mask4(chunk: &[f64; 4], target: f64) -> u32 {
    lane_mask(chunk, |value| *value == target)
}

#[inline(always)]
fn swar_stop_ascii(word: u64) -> u64 {
    const H: u64 = 0x8080_8080_8080_8080;
    const ONES: u64 = 0x0101_0101_0101_0101;
    let q = word ^ (u64::from(b'"') * ONES);
    let b = word ^ (u64::from(b'\\') * ONES);
    let stop = (q.wrapping_sub(ONES) & !q) | (b.wrapping_sub(ONES) & !b);
    (stop | (word.wrapping_sub(0x2020_2020_2020_2020) & !word)) & H
}

#[inline(always)]
pub(crate) fn short_ascii_clean(w0: u64, w1: u64, len: u8) -> bool {
    let pad = |w: u64, n: u8| -> u64 {
        if n >= 8 {
            w
        } else {
            w | (0x2020_2020_2020_2020u64 << (u32::from(n) * 8))
        }
    };
    let m0 = swar_stop_ascii(pad(w0, len));
    let m1 = if len > 8 {
        swar_stop_ascii(pad(w1, len - 8))
    } else {
        0
    };
    (m0 | m1) == 0
}

#[inline(always)]
pub(crate) fn copy_json_ascii_clean(dst: &mut [u8], src: &[u8]) -> usize {
    let clean = crate::builtins::json_codec::find_json_special_ascii(src, 0);
    dst[..clean].copy_from_slice(&src[..clean]);
    clean
}

// Emits baseline x86-64 `prefetcht0` via safe `core::hint::prefetch_read`
// so native GC marking hides cache misses without introducing `unsafe`.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(crate) fn prefetch_read<T>(r: &T) {
    core::hint::prefetch_read(core::ptr::from_ref(r), core::hint::Locality::L1);
}
