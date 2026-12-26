// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Room requests and cell-table growth helpers for the Wasm allocator.
//! Kept apart from `heap.rs` so the heap module stays within its line budget.

use super::trim::for_arenas;
use super::{GRANULE_BYTES, Heap, PAGE_GRANULES, UpvalueCell};
use crate::value::{ObjectId, UpvalId};

/// Minimum growth step once the cell slab reaches twice this size (256 KiB), keeping small
/// programs from doubling to 2 MiB when they only need a few pages above 1 MiB.
const MIN_STEP_GRANULES: usize = 128 * 1024 / GRANULE_BYTES;
/// The slab grows by an eighth of its length up to 2 MiB. Small steps limit unused tail
/// room while the allocator extends the slab in place at the top of Wasm linear memory.
const MAX_GROWTH_GRANULES: usize = 2 * 1024 * 1024 / GRANULE_BYTES;
/// The base address of the cell table, or zero before its first growth. The allocator uses
/// this hint to keep the table at the top of Wasm linear memory.
pub static CELL_TABLE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
/// Returns the cell table's last known base address, or zero before its first growth,
/// for the Wasm allocator to recognize the block that stays at the top of memory.
pub fn cell_table_hint() -> usize {
    CELL_TABLE.load(core::sync::atomic::Ordering::Relaxed)
}
/// Clears the cell-table hint when the table is released so a reused address is not mistaken
/// for a new cell table by the Wasm allocator.
pub fn clear_cell_table_hint() {
    CELL_TABLE.store(0, core::sync::atomic::Ordering::Relaxed);
}
static ROOM_PTR: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static ROOM_OLD: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static ROOM_NEW: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
/// Returns and clears the pending `(ptr, old_bytes, new_bytes)` room request for an upcoming
/// arena growth so the Wasm allocator can slide the cell table up only when needed.
pub fn take_room_request() -> Option<(usize, usize, usize)> {
    let new_bytes = ROOM_NEW.swap(0, core::sync::atomic::Ordering::Relaxed);
    if new_bytes == 0 {
        return None;
    }
    let ptr = ROOM_PTR.load(core::sync::atomic::Ordering::Relaxed);
    let old_bytes = ROOM_OLD.load(core::sync::atomic::Ordering::Relaxed);
    Some((ptr, old_bytes, new_bytes))
}
/// Records a pending `(ptr, old_bytes, new_bytes)` room request for allocator tests.
/// Production callers go through `Heap::make_room_below_table` on Wasm instead.
pub fn set_room_request(ptr: usize, old_bytes: usize, new_bytes: usize) {
    let ord = core::sync::atomic::Ordering::Relaxed;
    ROOM_PTR.store(ptr, ord);
    ROOM_OLD.store(old_bytes, ord);
    ROOM_NEW.store(new_bytes, ord);
}

type ZeroedBytesAlloc = fn(usize) -> Option<Vec<u8>>;
static ZEROED_BYTES: std::sync::OnceLock<ZeroedBytesAlloc> = std::sync::OnceLock::new();

/// Registers the embedder's fallible zeroed `Vec<u8>` allocator for `ArrayBuffer` backing
/// stores so Wasm builds route through `alloc_zeroed` without aborting on OOM.
pub fn set_zeroed_bytes_alloc(alloc: fn(usize) -> Option<Vec<u8>>) {
    let _ = ZEROED_BYTES.set(alloc);
}

/// Allocates a zeroed `Vec<u8>` of length `len`, returning `None` on OOM so JS throws
/// `RangeError` instead of aborting. Falls back to `try_reserve_exact` + `resize`.
pub(crate) fn try_alloc_zeroed_bytes(len: usize) -> Option<Vec<u8>> {
    if let Some(&alloc) = ZEROED_BYTES.get() {
        return alloc(len);
    }
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).ok()?;
    bytes.resize(len, 0);
    Some(bytes)
}

#[cfg(all(test, not(target_arch = "wasm32"), not(feature = "gc_zeal")))]
thread_local! {
    static FORCE_MOVE_CELLS: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

#[cfg(all(test, not(target_arch = "wasm32"), not(feature = "gc_zeal")))]
pub(crate) fn set_force_move_cells(enabled: bool) {
    FORCE_MOVE_CELLS.with(|flag| flag.set(enabled));
}

fn make_room_in_cells(
    cells: &mut Vec<[u64; 2]>,
    last_room_request: &mut (usize, usize),
    req: Option<(usize, usize, usize)>,
) {
    #[cfg(all(test, not(target_arch = "wasm32"), not(feature = "gc_zeal")))]
    {
        if let Some((ptr, _, new_bytes)) = req
            && FORCE_MOVE_CELLS.with(core::cell::Cell::get)
            && *last_room_request != (ptr, new_bytes)
        {
            *last_room_request = (ptr, new_bytes);
            let mut moved = Vec::with_capacity(cells.capacity() + PAGE_GRANULES as usize);
            moved.extend_from_slice(cells);
            *cells = moved;
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (cells, last_room_request, req);
    }
    #[cfg(target_arch = "wasm32")]
    {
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
        *last_room_request = (ptr, new_bytes);
        let ord = core::sync::atomic::Ordering::Relaxed;
        CELL_TABLE.store(cells.as_ptr() as usize, ord);
        ROOM_PTR.store(ptr & !1, ord);
        ROOM_OLD.store(old_bytes, ord);
        ROOM_NEW.store(new_bytes, ord);
        if cap > cells.len() {
            cells.shrink_to(cap - 1);
        } else {
            cells.reserve_exact(PAGE_GRANULES as usize);
        }
        ROOM_NEW.store(0, ord);
        CELL_TABLE.store(cells.as_ptr() as usize, ord);
    }
}

/// Doubles small slabs up to 256 KiB, then adds a page-aligned eighth clamped to 128 KiB..2 MiB.
/// Keeping steps modest avoids reserving unused megabytes while the table grows in place.
pub(super) fn growth(len: usize, additional: usize) -> usize {
    let step = if len < 2 * MIN_STEP_GRANULES {
        len
    } else {
        (len / 8)
            .clamp(MIN_STEP_GRANULES, MAX_GROWTH_GRANULES)
            .next_multiple_of(PAGE_GRANULES as usize)
    };
    step.max(additional)
}

pub(super) fn written_growth(written: &Vec<ObjectId>) -> Option<(usize, usize, usize)> {
    if written.len() != written.capacity() {
        return None;
    }
    let old_bytes = written.capacity() * core::mem::size_of::<ObjectId>();
    let new_bytes = written.capacity().max(4) * 2 * core::mem::size_of::<ObjectId>();
    if new_bytes < 256 * 1024 {
        return None;
    }
    Some((written.as_ptr() as usize, old_bytes, new_bytes))
}

impl Heap {
    pub(super) fn reserve_granules(&mut self, additional: usize) {
        let len = self.cells.len();
        if len + additional > self.cells.capacity() {
            self.strings.clear_large_view();
            let add = growth(len, additional);
            // Publish the hint only once `cells` reaches the 256 KiB top-block threshold so
            // pre-promotion code sees `cell_table_hint() == 0` while `promote_top` still hits.
            if (len + add) * GRANULE_BYTES >= 256 * 1024 {
                let hint = self.cells.as_ptr() as usize;
                CELL_TABLE.store(hint, core::sync::atomic::Ordering::Relaxed);
            }
            self.cells.reserve_exact(add);
            if self.cells.capacity() * GRANULE_BYTES >= 256 * 1024 {
                let current = self.cells.as_ptr() as usize;
                CELL_TABLE.store(current, core::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    pub(crate) fn make_room_below_table(&mut self, req: Option<(usize, usize, usize)>) {
        make_room_in_cells(&mut self.cells, &mut self.last_room_request, req);
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn ensure_room_below(&mut self, bytes: usize) {
        self.strings.clear_large_view();
        self.last_room_request = (0, 0);
        self.make_room_below_table(Some((0, 0, bytes)));
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn ensure_growth_room_below(
        &mut self,
        ptr: usize,
        old_bytes: usize,
        new_bytes: usize,
    ) {
        self.strings.clear_large_view();
        self.last_room_request = (0, 0);
        self.make_room_below_table(Some((ptr, old_bytes, new_bytes)));
    }

    /// Allocates an upvalue cell, reserving room below `Heap::cells` before slot growth.
    /// Keeps the common path to one capacity check while preventing fallback table copies.
    pub fn alloc_upvalue(&mut self, cell: UpvalueCell) -> UpvalId {
        if self.upvalues.at_capacity_for_room() {
            self.ensure_upvalues_slot_room();
        }
        UpvalId::new(self.upvalues.alloc_id(cell))
    }

    #[cold]
    #[inline(never)]
    fn ensure_upvalues_slot_room(&mut self) {
        if let Some(req) = self.upvalues.exact_growth_request() {
            self.last_room_request = (0, 0);
            self.make_room_below_table(Some(req));
        }
    }

    #[inline]
    pub fn alloc_elements(&mut self, kind: super::ElementsKind) -> crate::value::ElementsId {
        if self.elements.slots.at_capacity_for_room() {
            self.ensure_elements_slot_room();
        }
        let id = self.elements.alloc(kind);
        if self.elements.slots.has_grown() {
            self.ask_for_look();
        }
        id
    }

    #[cold]
    #[inline(never)]
    pub(super) fn ensure_elements_slot_room(&mut self) {
        if let Some(req) = self.elements.slots.exact_growth_request() {
            self.last_room_request = (0, 0);
            self.make_room_below_table(Some(req));
        }
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn ensure_arena_room(&mut self) {
        // A single imminent arena may extend in place if it sits at the end of the main heap.
        // When two or more arenas are due together, one can block the other, so reserve both.
        self.strings.clear_large_view();
        let mut due: Option<(usize, usize, usize)> = None;
        let mut max_old = 0usize;
        for_arenas!(
            self,
            |arena| if let Some((ptr, old, new)) = arena.imminent_growth() {
                due = Some(match due {
                    Some((first, _, sum)) if max_old >= old => (first, 0, sum.saturating_add(new)),
                    Some((_, _, sum)) => {
                        max_old = old;
                        (ptr, 0, sum.saturating_add(new))
                    }
                    None => {
                        max_old = old;
                        (ptr, old, new)
                    }
                });
            }
        );
        let _ = max_old;
        self.make_room_below_table(due);
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn commit_array_buffer(&mut self, slot: u32, need_end: usize) -> bool {
        let Some((ptr, old_len, new_len)) = self
            .array_buffers
            .get_raw(slot)
            .and_then(|buf| buf.commit_plan(need_end))
        else {
            return true;
        };
        if new_len >= 128 * 1024 {
            if old_len == 0 {
                self.ensure_room_below(new_len);
            } else {
                self.ensure_growth_room_below(ptr, old_len, new_len);
            }
        }
        let ok = self.array_buffers.get_raw_mut(slot).is_some_and(|mut buf| {
            let min_end = need_end.next_multiple_of(8).min(buf.len());
            buf.commit_to(new_len)
                || (min_end != new_len && buf.commit_to(min_end))
                || (min_end > need_end && buf.commit_to(need_end))
        });
        if ok {
            self.notice_buffers();
        }
        ok
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn note_lazy_miss(&mut self, slot: u32, need_end: usize) -> bool {
        let should_commit = self
            .array_buffers
            .get_raw(slot)
            .is_some_and(super::data::ArrayBufferData::take_lazy_miss);
        if should_commit {
            return self.commit_array_buffer(slot, need_end);
        }
        true
    }

    pub(crate) fn write_array_buffer_element(
        &mut self,
        slot: u32,
        start: usize,
        src: &[u8],
    ) -> Option<bool> {
        let (need_end, committed) = {
            let buf = self.array_buffers.get_raw(slot)?;
            (buf.write_need_end(start, src)?, buf.committed_len())
        };
        if need_end > 0 {
            if !self.commit_array_buffer(slot, need_end) {
                return Some(false);
            }
        } else if start + src.len() > committed {
            let _ = self.note_lazy_miss(slot, start + src.len());
        }
        self.array_buffers
            .get_raw_mut_same_bytes(slot)?
            .write_into_committed(start, src);
        Some(true)
    }

    pub(crate) fn write_array_buffer_bytes(
        &mut self,
        slot: u32,
        start: usize,
        src: &[u8],
    ) -> Option<bool> {
        let need_end = self
            .array_buffers
            .get_raw(slot)?
            .write_need_end(start, src)?;
        if need_end > 0 && !self.commit_array_buffer(slot, need_end) {
            return Some(false);
        }
        self.array_buffers
            .get_raw_mut_same_bytes(slot)?
            .write_into_committed(start, src);
        Some(true)
    }

    #[cfg(all(test, not(target_arch = "wasm32"), not(feature = "gc_zeal")))]
    pub(crate) fn reset_room_request(&mut self) {
        self.last_room_request = (0, 0);
    }
}
