// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Single-threaded WebAssembly platform layer: fixed-address statics, simd128
//! kernels, Wasm stack and warmup budgets, and top-of-memory cell-table hooks.

use core::cell::{Cell, OnceCell, RefCell};
use core::sync::atomic::{AtomicBool, Ordering};
use alloc::vec::Vec;

use crate::heap::{GRANULE_BYTES, PAGE_GRANULES};
use crate::value::Value;

use super::{
    CELL_TABLE, ROOM_NEW, ROOM_OLD, ROOM_PTR, claim_cell_table_hint, clear_cell_table_hint_if,
    top_block_growth,
};

#[cfg(target_feature = "atomics")]
compile_error!("wind wasm32 platform layer assumes single-threaded linear memory without atomics");

/// Fixed-address static storage matching `std`'s single-threaded wasm32 TLS so
/// `vm/slot.rs` loads and stores active frame cells without checks or calls.
#[repr(transparent)]
pub(crate) struct LocalSlot<T>(T);

// SAFETY: wasm32 without `atomics` runs on a single thread in linear memory,
// and enabling `atomics` is rejected at compile time above so races cannot occur.
#[allow(
    unsafe_code,
    reason = "single-threaded wasm32 target rejects atomics at compile time"
)]
unsafe impl<T> Sync for LocalSlot<T> {}

impl<T: 'static> LocalSlot<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self(value)
    }

    #[inline(always)]
    pub(crate) fn with<R>(&'static self, f: impl FnOnce(&T) -> R) -> R {
        f(&self.0)
    }
}

impl<T: 'static> LocalSlot<Cell<T>> {
    #[inline(always)]
    pub(crate) fn get(&'static self) -> T
    where
        T: Copy,
    {
        self.0.get()
    }

    #[inline(always)]
    pub(crate) fn set(&'static self, value: T) {
        self.0.set(value);
    }

    #[inline(always)]
    pub(crate) fn replace(&'static self, value: T) -> T {
        self.0.replace(value)
    }
}

impl<T: 'static> LocalSlot<RefCell<T>> {
    #[inline(always)]
    pub(crate) fn with_borrow<R>(&'static self, f: impl FnOnce(&T) -> R) -> R {
        f(&self.0.borrow())
    }

    #[inline(always)]
    pub(crate) fn with_borrow_mut<R>(&'static self, f: impl FnOnce(&mut T) -> R) -> R {
        f(&mut self.0.borrow_mut())
    }
}

/// Lazily initialized single-threaded static for caches whose type has no const
/// constructor, reusing `LocalSlot`'s single audited `Sync` implementation.
pub(crate) struct LazyLocalSlot<T> {
    cell: LocalSlot<OnceCell<T>>,
    init: fn() -> T,
}

impl<T: 'static> LazyLocalSlot<T> {
    pub(crate) const fn new(init: fn() -> T) -> Self {
        Self {
            cell: LocalSlot::new(OnceCell::new()),
            init,
        }
    }

    #[cold]
    #[inline(never)]
    fn init_slow(&'static self) -> &'static T {
        self.cell.0.get_or_init(self.init)
    }

    #[inline(always)]
    pub(crate) fn with<R>(&'static self, f: impl FnOnce(&T) -> R) -> R {
        let value = self.cell.0.get().unwrap_or_else(|| self.init_slow());
        f(value)
    }
}

macro_rules! wind_local {
    () => {};
    (
        $(#[$attr:meta])*
        $vis:vis static $name:ident: $ty:ty = const { $init:expr };
        $($rest:tt)*
    ) => {
        $(#[$attr])*
        $vis static $name: $crate::platform::LocalSlot<$ty> =
            $crate::platform::LocalSlot::new($init);
        $crate::platform::wind_local!($($rest)*);
    };
    (
        $(#[$attr:meta])*
        $vis:vis static $name:ident: $ty:ty = $init:expr;
        $($rest:tt)*
    ) => {
        $(#[$attr])*
        $vis static $name: $crate::platform::LazyLocalSlot<$ty> = {
            fn init() -> $ty {
                $init
            }
            $crate::platform::LazyLocalSlot::new(init)
        };
        $crate::platform::wind_local!($($rest)*);
    };
}

pub(crate) use wind_local;

/// Write-once instance static backed by `OnceCell` on single-threaded wasm32;
/// `new` keeps the `Send + Sync` bound so all targets enforce thread-safe types.
pub(crate) struct OnceSlot<T>(LocalSlot<OnceCell<T>>);

impl<T: 'static> OnceSlot<T> {
    pub(crate) const fn new() -> Self
    where
        T: Send + Sync,
    {
        Self(LocalSlot::new(OnceCell::new()))
    }

    #[inline(always)]
    pub(crate) fn get(&self) -> Option<&T> {
        self.0.0.get()
    }

    pub(crate) fn set(&self, value: T) -> Result<(), T> {
        self.0.0.set(value)
    }

    pub(crate) fn get_or_init(&self, f: impl FnOnce() -> T) -> &T {
        self.0.0.get_or_init(f)
    }
}

/// One value that every runtime of the instance changes. A single thread owns the
/// linear memory, so it needs no lock.
pub(crate) struct SharedSlot<T>(LocalSlot<RefCell<T>>);

impl<T: 'static> SharedSlot<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self(LocalSlot::new(RefCell::new(value)))
    }

    pub(crate) fn with_mut<R>(&'static self, f: impl FnOnce(&mut T) -> R) -> R {
        self.0.with_borrow_mut(f)
    }
}

/// Shadow plus native stack budget for Wasm hosts whose stacks are about 1 MiB.
/// Leaves headroom below both the shadow stack and the host's native call stack.
pub(crate) const STACK_BUDGET: usize = 660 * 1024;

/// Empty loop entries run once per instance to trigger tier-up of `run_u32`
/// before scripts execute on the Wasm host.
pub(crate) const PRIME_INTERPRETER_CALLS: u32 = 128;

pub(crate) fn default_hash_seed(_s0: u64, _s1: u64) -> u64 {
    panic!(
        "wind hash seed source not installed on wasm32: \
         call wind::set_seed_source() before running JS"
    );
}

#[inline(always)]
pub(crate) const fn mum(a: u64, b: u64) -> u64 {
    crate::hash::mum_32(a, b)
}

#[inline(always)]
pub(crate) fn console_write_default(_line: &str) {}

static TOP_TABLE_ALLOCATOR: AtomicBool = AtomicBool::new(false);

/// Returns the cell table's last known base address for the embedder allocator
/// and records that a top-block allocator is active for this instance.
pub fn cell_table_hint() -> usize {
    TOP_TABLE_ALLOCATOR.store(true, Ordering::Relaxed);
    CELL_TABLE.load(Ordering::Relaxed)
}

/// Reads the cell table's address for compiler scratch checks without marking
/// `TOP_TABLE_ALLOCATOR`, so stock allocators stay on doubling growth.
#[inline(always)]
pub(crate) fn cell_table_addr() -> usize {
    CELL_TABLE.load(Ordering::Relaxed)
}

/// Returns and clears the pending `(ptr, old_bytes, new_bytes)` room request
/// so the top-block allocator slides the cell table up only when needed.
pub fn take_room_request() -> Option<(usize, usize, usize)> {
    TOP_TABLE_ALLOCATOR.store(true, Ordering::Relaxed);
    let new_bytes = ROOM_NEW.swap(0, Ordering::Relaxed);
    if new_bytes == 0 {
        return None;
    }
    let ptr = ROOM_PTR.load(Ordering::Relaxed);
    let old_bytes = ROOM_OLD.load(Ordering::Relaxed);
    Some((ptr, old_bytes, new_bytes))
}

#[inline(always)]
pub(crate) fn publish_cell_table(cell_table_ptr: &mut usize, ptr: usize) {
    if claim_cell_table_hint(*cell_table_ptr, ptr) {
        *cell_table_ptr = ptr;
    }
}

#[inline(always)]
pub(crate) fn release_cell_table(cell_table_ptr: &mut usize) {
    clear_cell_table_hint_if(core::mem::replace(cell_table_ptr, 0));
}

pub(crate) fn make_room_in_cells(
    cells: &mut Vec<[u64; 2]>,
    cell_table_ptr: &mut usize,
    last_room_request: &mut (usize, usize),
    req: Option<(usize, usize, usize)>,
) {
    if !TOP_TABLE_ALLOCATOR.load(Ordering::Relaxed) {
        return;
    }
    let Some((ptr, old_bytes, new_bytes)) = req else {
        return;
    };
    if *last_room_request == (ptr, new_bytes) {
        return;
    }
    let cap = cells.capacity();
    if cap * GRANULE_BYTES < 256 * 1024 {
        return;
    }
    let before = cells.as_ptr() as usize;
    if !claim_cell_table_hint(*cell_table_ptr, before) {
        return;
    }
    *cell_table_ptr = before;
    *last_room_request = (ptr, new_bytes);
    ROOM_PTR.store(ptr & !1, Ordering::Relaxed);
    ROOM_OLD.store(old_bytes, Ordering::Relaxed);
    ROOM_NEW.store(new_bytes, Ordering::Relaxed);
    if cap > cells.len() {
        cells.shrink_to(cap - 1);
    } else {
        cells.reserve_exact(PAGE_GRANULES as usize);
    }
    ROOM_NEW.store(0, Ordering::Relaxed);
    let after = cells.as_ptr() as usize;
    if claim_cell_table_hint(*cell_table_ptr, after) {
        *cell_table_ptr = after;
    }
}

#[inline(always)]
pub(crate) fn cell_table_growth(len: usize, additional: usize) -> usize {
    if !TOP_TABLE_ALLOCATOR.load(Ordering::Relaxed) {
        return len.max(additional);
    }
    top_block_growth(len, additional)
}

#[cfg(all(test, not(feature = "gc_zeal")))]
pub(crate) fn set_force_move_cells(_enabled: bool) {}

#[cfg(target_feature = "simd128")]
#[inline(always)]
pub(crate) fn u64_lane_mask4(chunk: &[Value; 4], target: u64) -> u32 {
    use core::arch::wasm32::{i64x2_bitmask, i64x2_eq, u64x2, v128_any_true, v128_or};
    let needle = u64x2(target, target);
    let first = u64x2(chunk[0].to_bits(), chunk[1].to_bits());
    let second = u64x2(chunk[2].to_bits(), chunk[3].to_bits());
    let eq0 = i64x2_eq(first, needle);
    let eq1 = i64x2_eq(second, needle);
    if !v128_any_true(v128_or(eq0, eq1)) {
        return 0;
    }
    u32::from(i64x2_bitmask(eq0)) | (u32::from(i64x2_bitmask(eq1)) << 2)
}

#[cfg(target_feature = "simd128")]
#[inline(always)]
pub(crate) fn u64_pair_mask2(chunk: &[Value; 2], a: u64, b: u64) -> u32 {
    use core::arch::wasm32::{i64x2_bitmask, i64x2_eq, u64x2, v128_any_true, v128_or};
    let value = u64x2(chunk[0].to_bits(), chunk[1].to_bits());
    let eq = v128_or(i64x2_eq(value, u64x2(a, a)), i64x2_eq(value, u64x2(b, b)));
    if !v128_any_true(eq) {
        return 0;
    }
    u32::from(i64x2_bitmask(eq))
}

#[cfg(target_feature = "simd128")]
#[inline(always)]
pub(crate) fn find_u64_pair_fwd(slice: &[Value], a: u64, b: u64) -> Option<usize> {
    use core::arch::wasm32::{i64x2_bitmask, i64x2_eq, u64x2, v128_any_true, v128_or};
    let needle_a = u64x2(a, a);
    let needle_b = u64x2(b, b);
    let (chunks, tail) = slice.as_chunks::<4>();
    for (index, chunk) in chunks.iter().enumerate() {
        let v0 = u64x2(chunk[0].to_bits(), chunk[1].to_bits());
        let v1 = u64x2(chunk[2].to_bits(), chunk[3].to_bits());
        let eq0 = v128_or(i64x2_eq(v0, needle_a), i64x2_eq(v0, needle_b));
        let eq1 = v128_or(i64x2_eq(v1, needle_a), i64x2_eq(v1, needle_b));
        if v128_any_true(v128_or(eq0, eq1)) {
            let mask = u32::from(i64x2_bitmask(eq0)) | (u32::from(i64x2_bitmask(eq1)) << 2);
            return Some(index * 4 + mask.trailing_zeros() as usize);
        }
    }
    let base = chunks.len() * 4;
    tail.iter()
        .position(|value| {
            let bits = value.to_bits();
            bits == a || bits == b
        })
        .map(|offset| base + offset)
}

#[cfg(target_feature = "simd128")]
#[inline(always)]
pub(crate) fn i32_lane_mask4(chunk: &[i32; 4], needle: i32) -> u32 {
    use core::arch::wasm32::{i32x4, i32x4_bitmask, i32x4_eq, i32x4_splat};
    let value = i32x4(chunk[0], chunk[1], chunk[2], chunk[3]);
    u32::from(i32x4_bitmask(i32x4_eq(value, i32x4_splat(needle))))
}

#[cfg(target_feature = "simd128")]
#[inline(always)]
pub(crate) fn f64_lane_mask4(chunk: &[f64; 4], target: f64) -> u32 {
    use core::arch::wasm32::{f64x2, f64x2_eq, f64x2_splat, i64x2_bitmask, v128_any_true, v128_or};
    let needle = f64x2_splat(target);
    let eq0 = f64x2_eq(f64x2(chunk[0], chunk[1]), needle);
    let eq1 = f64x2_eq(f64x2(chunk[2], chunk[3]), needle);
    if !v128_any_true(v128_or(eq0, eq1)) {
        return 0;
    }
    u32::from(i64x2_bitmask(eq0)) | (u32::from(i64x2_bitmask(eq1)) << 2)
}

#[cfg(target_feature = "simd128")]
#[inline(always)]
pub(crate) fn short_ascii_clean(w0: u64, w1: u64, len: u8) -> bool {
    use core::arch::wasm32::{i8x16_bitmask, i8x16_eq, u8x16_lt, u8x16_splat, u64x2, v128_or};
    let v = u64x2(w0, w1);
    let bad = v128_or(
        u8x16_lt(v, u8x16_splat(0x20)),
        v128_or(
            i8x16_eq(v, u8x16_splat(b'"')),
            i8x16_eq(v, u8x16_splat(b'\\')),
        ),
    );
    (u32::from(i8x16_bitmask(bad)) & ((1u32 << len) - 1)) == 0
}

#[cfg(target_feature = "simd128")]
#[inline(always)]
pub(crate) fn copy_json_ascii_clean(dst: &mut [u8], src: &[u8]) -> usize {
    use core::arch::wasm32::{
        i8x16_bitmask, i8x16_eq, u8x16_lt, u8x16_splat, u64x2, v128_any_true, v128_or,
    };
    let (s20, sq, sb) = (u8x16_splat(0x20), u8x16_splat(b'"'), u8x16_splat(b'\\'));
    let mut offset = 0usize;
    while offset + 16 <= src.len() {
        let c = &src[offset..offset + 16];
        let lo = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        let hi = u64::from_le_bytes([c[8], c[9], c[10], c[11], c[12], c[13], c[14], c[15]]);
        let v = u64x2(lo, hi);
        let bad = v128_or(u8x16_lt(v, s20), v128_or(i8x16_eq(v, sq), i8x16_eq(v, sb)));
        if v128_any_true(bad) {
            let k = i8x16_bitmask(bad).trailing_zeros() as usize;
            dst[offset..offset + k].copy_from_slice(&src[offset..offset + k]);
            return offset + k;
        }
        dst[offset..offset + 16].copy_from_slice(c);
        offset += 16;
    }
    while offset < src.len() {
        let b = src[offset];
        if b == b'"' || b == b'\\' || b < 0x20 {
            return offset;
        }
        dst[offset] = b;
        offset += 1;
    }
    offset
}

#[cfg(not(target_feature = "simd128"))]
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

#[cfg(not(target_feature = "simd128"))]
#[inline(always)]
pub(crate) fn u64_lane_mask4(chunk: &[Value; 4], target: u64) -> u32 {
    lane_mask(chunk, |value| value.to_bits() == target)
}

#[cfg(not(target_feature = "simd128"))]
#[inline(always)]
pub(crate) fn u64_pair_mask2(chunk: &[Value; 2], a: u64, b: u64) -> u32 {
    lane_mask(chunk, |value| {
        let bits = value.to_bits();
        bits == a || bits == b
    })
}

#[cfg(not(target_feature = "simd128"))]
#[inline(always)]
pub(crate) fn find_u64_pair_fwd(slice: &[Value], a: u64, b: u64) -> Option<usize> {
    slice.iter().position(|value| {
        let bits = value.to_bits();
        bits == a || bits == b
    })
}

#[cfg(not(target_feature = "simd128"))]
#[inline(always)]
pub(crate) fn i32_lane_mask4(chunk: &[i32; 4], needle: i32) -> u32 {
    lane_mask(chunk, |value| *value == needle)
}

#[cfg(not(target_feature = "simd128"))]
#[inline(always)]
pub(crate) fn f64_lane_mask4(chunk: &[f64; 4], target: f64) -> u32 {
    lane_mask(chunk, |value| *value == target)
}

#[cfg(not(target_feature = "simd128"))]
#[inline(always)]
fn swar_stop_ascii(word: u64) -> u64 {
    const H: u64 = 0x8080_8080_8080_8080;
    const ONES: u64 = 0x0101_0101_0101_0101;
    let q = word ^ (u64::from(b'"') * ONES);
    let b = word ^ (u64::from(b'\\') * ONES);
    let stop = (q.wrapping_sub(ONES) & !q) | (b.wrapping_sub(ONES) & !b);
    (stop | (word.wrapping_sub(0x2020_2020_2020_2020) & !word)) & H
}

#[cfg(not(target_feature = "simd128"))]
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

#[cfg(not(target_feature = "simd128"))]
#[inline(always)]
pub(crate) fn copy_json_ascii_clean(dst: &mut [u8], src: &[u8]) -> usize {
    let clean = crate::builtins::json_codec::find_json_special_ascii(src, 0);
    dst[..clean].copy_from_slice(&src[..clean]);
    clean
}
