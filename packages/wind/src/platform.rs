// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compile-time target selection for single-threaded Wasm and generic platforms.
//! Isolates target-specific cfgs, static storage, SIMD kernels, and packed pointers here.

use core::sync::atomic::{AtomicUsize, Ordering};

pub(crate) mod math;

#[cfg(target_arch = "wasm32")]
mod wasm32;
#[cfg(target_arch = "wasm32")]
use wasm32 as imp;

#[cfg(not(target_arch = "wasm32"))]
mod generic;
#[cfg(not(target_arch = "wasm32"))]
use generic as imp;

pub(crate) use imp::wind_local;
#[cfg(target_arch = "wasm32")]
pub(crate) use wasm32::{LazyLocalSlot, LocalSlot};

pub(crate) use imp::{
    OnceSlot, PRIME_INTERPRETER_CALLS, STACK_BUDGET, SharedSlot, cell_table_addr,
    cell_table_growth, console_write_default, copy_json_ascii_clean, default_hash_seed,
    f64_lane_mask4, find_u64_pair_fwd, i32_lane_mask4, make_room_in_cells, mum, publish_cell_table,
    release_cell_table, short_ascii_clean, u64_lane_mask4, u64_pair_mask2,
};

pub use imp::{cell_table_hint, take_room_request};

#[cfg(all(test, not(feature = "gc_zeal")))]
pub(crate) use imp::set_force_move_cells;

/// Base address of the cell table, or zero before promotion to top of memory.
/// Embedder allocators read this side-channel to recognize the top-block slab.
pub static CELL_TABLE: AtomicUsize = AtomicUsize::new(0);

pub(super) static ROOM_PTR: AtomicUsize = AtomicUsize::new(0);
pub(super) static ROOM_OLD: AtomicUsize = AtomicUsize::new(0);
pub(super) static ROOM_NEW: AtomicUsize = AtomicUsize::new(0);

/// Clears the cell-table hint when the slab is released so a reused address
/// cannot be mistaken for a new cell table by the embedder allocator.
pub fn clear_cell_table_hint() {
    CELL_TABLE.store(0, Ordering::Release);
}

/// Clears `CELL_TABLE` only when it still holds `expected_ptr` so dropping a
/// secondary heap cannot wipe another live heap's top-block hint.
pub fn clear_cell_table_hint_if(expected_ptr: usize) -> bool {
    expected_ptr != 0
        && CELL_TABLE
            .compare_exchange(expected_ptr, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
}

/// Claims or updates `CELL_TABLE` via CAS from `prev_ptr` or zero so another
/// live heap's top-block hint is never overwritten.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn claim_cell_table_hint(prev_ptr: usize, new_ptr: usize) -> bool {
    let ord = (Ordering::AcqRel, Ordering::Acquire);
    new_ptr != 0
        && ((prev_ptr != 0
            && CELL_TABLE
                .compare_exchange(prev_ptr, new_ptr, ord.0, ord.1)
                .is_ok())
            || CELL_TABLE
                .compare_exchange(0, new_ptr, ord.0, ord.1)
                .is_ok())
}

/// Records a pending `(ptr, old_bytes, new_bytes)` room request for allocator tests.
/// Production Wasm builds write these atomics through `make_room_in_cells`.
pub fn set_room_request(ptr: usize, old_bytes: usize, new_bytes: usize) {
    ROOM_PTR.store(ptr, Ordering::Relaxed);
    ROOM_OLD.store(old_bytes, Ordering::Relaxed);
    ROOM_NEW.store(new_bytes, Ordering::Relaxed);
}

#[cfg(any(target_arch = "wasm32", test))]
const MIN_STEP_GRANULES: usize = 128 * 1024 / crate::heap::GRANULE_BYTES;

#[cfg(any(target_arch = "wasm32", test))]
const MAX_GROWTH_GRANULES: usize = 2 * 1024 * 1024 / crate::heap::GRANULE_BYTES;

/// Doubles slabs below 256 KiB and adds a page-aligned eighth up to 2 MiB above.
/// Small in-place steps limit unused tail room at the top of linear memory.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn top_block_growth(len: usize, additional: usize) -> usize {
    let step = if len < 2 * MIN_STEP_GRANULES {
        len
    } else {
        (len / 8)
            .clamp(MIN_STEP_GRANULES, MAX_GROWTH_GRANULES)
            .next_multiple_of(crate::heap::PAGE_GRANULES as usize)
    };
    step.max(additional)
}

#[cfg(target_pointer_width = "32")]
pub(crate) const fn assert_size_32<T>(expected: usize) {
    assert!(core::mem::size_of::<T>() == expected);
}

#[cfg(not(target_pointer_width = "32"))]
pub(crate) const fn assert_size_32<T>(_expected: usize) {}

#[cfg(target_pointer_width = "32")]
pub(crate) const fn assert_size_32_le<T>(max: usize) {
    assert!(core::mem::size_of::<T>() <= max);
}

#[cfg(not(target_pointer_width = "32"))]
pub(crate) const fn assert_size_32_le<T>(_max: usize) {}

/// Two exposed pointer values packed into one `u64` on 32-bit targets so hot
/// frame and cache records move both addresses in one 64-bit load or store.
#[cfg(target_pointer_width = "32")]
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PairPtr(u64);

#[cfg(target_pointer_width = "32")]
impl PairPtr {
    pub(crate) const EMPTY: Self = Self(0);

    #[inline(always)]
    pub(crate) const fn new(lo: usize, hi: usize) -> Self {
        Self((lo as u64) | ((hi as u64) << 32))
    }

    #[inline(always)]
    pub(crate) const fn lo(self) -> usize {
        self.0 as u32 as usize
    }

    #[inline(always)]
    pub(crate) const fn hi(self) -> usize {
        (self.0 >> 32) as u32 as usize
    }
}

#[cfg(not(target_pointer_width = "32"))]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PairPtr {
    lo: usize,
    hi: usize,
}

#[cfg(not(target_pointer_width = "32"))]
impl PairPtr {
    pub(crate) const EMPTY: Self = Self { lo: 0, hi: 0 };

    #[inline(always)]
    pub(crate) const fn new(lo: usize, hi: usize) -> Self {
        Self { lo, hi }
    }

    #[inline(always)]
    pub(crate) const fn lo(self) -> usize {
        self.lo
    }

    #[inline(always)]
    pub(crate) const fn hi(self) -> usize {
        self.hi
    }
}

/// Fixed 16-byte `PairPtr` storage so `CallEntry` keeps a power-of-two 32-byte
/// stride on both 32-bit and 64-bit targets.
#[cfg(target_pointer_width = "32")]
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct PaddedPairPtr {
    pair: PairPtr,
    _pad: u64,
}

#[cfg(target_pointer_width = "32")]
impl PaddedPairPtr {
    pub(crate) const EMPTY: Self = Self {
        pair: PairPtr::EMPTY,
        _pad: 0,
    };

    #[inline(always)]
    pub(crate) const fn new(lo: usize, hi: usize) -> Self {
        Self {
            pair: PairPtr::new(lo, hi),
            _pad: 0,
        }
    }

    #[inline(always)]
    pub(crate) const fn lo(self) -> usize {
        self.pair.lo()
    }

    #[inline(always)]
    pub(crate) const fn hi(self) -> usize {
        self.pair.hi()
    }
}

#[cfg(not(target_pointer_width = "32"))]
#[repr(transparent)]
#[derive(Clone, Copy)]
pub(crate) struct PaddedPairPtr(PairPtr);

#[cfg(not(target_pointer_width = "32"))]
impl PaddedPairPtr {
    pub(crate) const EMPTY: Self = Self(PairPtr::EMPTY);

    #[inline(always)]
    pub(crate) const fn new(lo: usize, hi: usize) -> Self {
        Self(PairPtr::new(lo, hi))
    }

    #[inline(always)]
    pub(crate) const fn lo(self) -> usize {
        self.0.lo()
    }

    #[inline(always)]
    pub(crate) const fn hi(self) -> usize {
        self.0.hi()
    }
}

/// Exposed pointer paired with a `u32` packed into one `u64` on 32-bit targets
/// so suspended generator restore reloads both in a single 64-bit read.
#[cfg(target_pointer_width = "32")]
#[repr(transparent)]
#[derive(Clone, Copy, Default)]
pub(crate) struct PtrAndU32(u64);

#[cfg(target_pointer_width = "32")]
impl PtrAndU32 {
    pub(crate) const EMPTY: Self = Self(0);

    #[inline(always)]
    pub(crate) const fn new(ptr: usize, val: u32) -> Self {
        Self((ptr as u64) | ((val as u64) << 32))
    }

    #[inline(always)]
    pub(crate) const fn ptr(self) -> usize {
        self.0 as u32 as usize
    }

    #[inline(always)]
    pub(crate) const fn val(self) -> u32 {
        (self.0 >> 32) as u32
    }
}

#[cfg(not(target_pointer_width = "32"))]
#[derive(Clone, Copy, Default)]
pub(crate) struct PtrAndU32 {
    ptr: usize,
    val: u32,
}

#[cfg(not(target_pointer_width = "32"))]
impl PtrAndU32 {
    pub(crate) const EMPTY: Self = Self { ptr: 0, val: 0 };

    #[inline(always)]
    pub(crate) const fn new(ptr: usize, val: u32) -> Self {
        Self { ptr, val }
    }

    #[inline(always)]
    pub(crate) const fn ptr(self) -> usize {
        self.ptr
    }

    #[inline(always)]
    pub(crate) const fn val(self) -> u32 {
        self.val
    }
}

/// Optional pointer pair packed into one `u64` (`0` = `None`) on 32-bit targets
/// so cold call-entry helpers return in a register instead of spilling to stack.
#[cfg(target_pointer_width = "32")]
#[repr(transparent)]
pub(crate) struct OptPtrPair<T, U>(u64, core::marker::PhantomData<(*mut T, *const U)>);

#[cfg(target_pointer_width = "32")]
impl<T, U> Clone for OptPtrPair<T, U> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

#[cfg(target_pointer_width = "32")]
impl<T, U> Copy for OptPtrPair<T, U> {}

#[cfg(target_pointer_width = "32")]
impl<T, U> OptPtrPair<T, U> {
    pub(crate) const NONE: Self = Self(0, core::marker::PhantomData);

    #[inline(always)]
    pub(crate) fn some(first: *mut T, second: *const U) -> Self {
        let lo = first.expose_provenance() as u32 as u64;
        let hi = second.expose_provenance() as u32 as u64;
        Self(lo | (hi << 32), core::marker::PhantomData)
    }

    #[inline(always)]
    pub(crate) fn into_option(self) -> Option<(*mut T, *const U)> {
        (self.0 != 0).then(|| {
            (
                core::ptr::with_exposed_provenance_mut(self.0 as u32 as usize),
                core::ptr::with_exposed_provenance((self.0 >> 32) as u32 as usize),
            )
        })
    }

    #[inline(always)]
    pub(crate) const fn to_bits(self) -> u64 {
        self.0
    }
}

#[cfg(not(target_pointer_width = "32"))]
pub(crate) struct OptPtrPair<T, U>(Option<(*mut T, *const U)>);

#[cfg(not(target_pointer_width = "32"))]
impl<T, U> Clone for OptPtrPair<T, U> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

#[cfg(not(target_pointer_width = "32"))]
impl<T, U> Copy for OptPtrPair<T, U> {}

#[cfg(not(target_pointer_width = "32"))]
impl<T, U> OptPtrPair<T, U> {
    pub(crate) const NONE: Self = Self(None);

    #[inline(always)]
    pub(crate) const fn some(first: *mut T, second: *const U) -> Self {
        Self(Some((first, second)))
    }

    #[inline(always)]
    pub(crate) const fn into_option(self) -> Option<(*mut T, *const U)> {
        self.0
    }
}
