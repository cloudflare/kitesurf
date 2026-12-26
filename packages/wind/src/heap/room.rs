// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Room requests and cell-table growth helpers for the Wasm allocator.
//! Kept apart from `heap.rs` so the heap module stays within its line budget.

use super::elements::{DENSE_MAX_GAP, ElementsArena, ElementsKind};
use super::trim::for_arenas;
use super::{GRANULE_BYTES, Heap, PAGE_GRANULES};
use crate::value::{ElementsId, ObjectId, Value};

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

type SlabRoomProbe = fn() -> Option<(usize, usize)>;
static SLAB_ROOM: std::sync::OnceLock<SlabRoomProbe> = std::sync::OnceLock::new();

/// Registers the embedder's read-only slab chunk lookahead probe so `Heap::ensure_arena_room`
/// slides `Heap::cells` before a permanent slab chunk lands above the table.
pub fn set_slab_room_probe(probe: SlabRoomProbe) {
    let _ = SLAB_ROOM.set(probe);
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

const ELEM_ROOM_MIN: usize = 256 * 1024;

fn elem_growth_request(
    elements: &ElementsArena,
    id: ElementsId,
    index: u32,
    value: Value,
) -> Option<(usize, usize, usize)> {
    let pos = index as usize;
    if pos >= crate::builtins::MAX_DENSE_ARRAY_LEN as usize {
        return None;
    }
    match elements.slots.get_raw(id.raw())? {
        ElementsKind::PackedValues(data) => {
            let cap = data.capacity();
            if pos < cap || pos > data.len() + DENSE_MAX_GAP as usize {
                return None;
            }
            let old = cap.saturating_mul(core::mem::size_of::<Value>());
            let new_cap = (pos + 1).max(cap.saturating_mul(2));
            let new = new_cap.saturating_mul(core::mem::size_of::<Value>());
            (new >= ELEM_ROOM_MIN).then_some((data.as_ptr() as usize, old, new))
        }
        ElementsKind::PackedF64(data) => {
            let cap = data.capacity();
            if value.is_number() && pos <= data.len() {
                if pos < cap {
                    return None;
                }
                let old = cap.saturating_mul(core::mem::size_of::<f64>());
                let new_cap = (pos + 1).max(cap.saturating_mul(2));
                let new = new_cap.saturating_mul(core::mem::size_of::<f64>());
                return (new >= ELEM_ROOM_MIN).then_some((data.as_ptr() as usize, old, new));
            }
            if pos > data.len() + DENSE_MAX_GAP as usize {
                return None;
            }
            let new = data
                .len()
                .max(pos + 1)
                .saturating_mul(core::mem::size_of::<Value>());
            (new >= ELEM_ROOM_MIN).then_some((0, 0, new))
        }
        ElementsKind::PackedI32(data) => {
            let cap = data.capacity();
            if value.is_i32() && pos <= data.len() {
                if pos < cap {
                    return None;
                }
                let old = cap.saturating_mul(core::mem::size_of::<i32>());
                let new_cap = (pos + 1).max(cap.saturating_mul(2));
                let new = new_cap.saturating_mul(core::mem::size_of::<i32>());
                return (new >= ELEM_ROOM_MIN).then_some((data.as_ptr() as usize, old, new));
            }
            if pos > data.len() + DENSE_MAX_GAP as usize {
                return None;
            }
            let new = data
                .len()
                .max(pos + 1)
                .saturating_mul(core::mem::size_of::<Value>());
            (new >= ELEM_ROOM_MIN).then_some((0, 0, new))
        }
        _ => None,
    }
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
        if let Some((key, need)) = SLAB_ROOM.get().and_then(|probe| probe()) {
            due = Some(match due {
                Some((first, _, sum)) => (first, 0, sum.saturating_add(need)),
                None => (key, 0, need),
            });
        }
        self.make_room_below_table(due);
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn make_room_now(&mut self, req: Option<(usize, usize, usize)>) {
        self.strings.clear_large_view();
        self.last_room_request = (0, 0);
        self.make_room_below_table(req);
    }

    #[inline(always)]
    pub(crate) fn ensure_elements_slot_room(&mut self) {
        if self.elements.slots.at_capacity_for_room() {
            let req = self.elements.slots.exact_growth_request();
            self.make_room_now(req);
        }
    }

    #[inline(always)]
    pub(crate) fn push_one_elem(&mut self, id: ElementsId, value: Value) -> Value {
        self.elements.assert_mutable(id);
        let raw = id.raw();
        let max = crate::builtins::MAX_DENSE_ARRAY_LEN as usize;
        let Some(slot) = self.elements.slots.slot_mut(raw) else {
            return Value::EMPTY;
        };
        match slot {
            ElementsKind::PackedI32(data)
                if value.is_i32() && data.len() < data.capacity() && data.len() < max =>
            {
                data.push(value.as_i32_unchecked());
                return Value::from_i32(data.len() as i32);
            }
            ElementsKind::PackedF64(data)
                if value.is_number() && data.len() < data.capacity() && data.len() < max =>
            {
                data.push(value.as_f64().unwrap_or(f64::NAN));
                return Value::from_i32(data.len() as i32);
            }
            ElementsKind::PackedValues(data)
                if data.len() < data.capacity() && data.len() < max =>
            {
                let at = data.len();
                data.push(value);
                let len = data.len() as i32;
                if value.is_gc_managed() {
                    self.elements.slots.note_write_at(raw, at);
                }
                return Value::from_i32(len);
            }
            ElementsKind::Sparse(_) => return Value::EMPTY,
            _ => {}
        }
        self.push_one_elem_slow(id, value)
    }

    #[cold]
    #[inline(never)]
    fn push_one_elem_slow(&mut self, id: ElementsId, value: Value) -> Value {
        let len = self.elements.len(id);
        if let Some(req) = elem_growth_request(&self.elements, id, len, value) {
            self.make_room_now(Some(req));
        }
        self.elements.push_one_grow(id, value)
    }

    #[inline(always)]
    pub(crate) fn fill_or_append_elem(
        &mut self,
        id: ElementsId,
        index: u32,
        value: Value,
    ) -> Option<bool> {
        self.elements.assert_mutable(id);
        let raw = id.raw();
        let pos = index as usize;
        let max = crate::builtins::MAX_DENSE_ARRAY_LEN as usize;
        match self.elements.slots.slot_mut(raw)? {
            ElementsKind::PackedValues(data) if pos < data.len() => {
                data[pos] = value;
                if value.is_gc_managed() {
                    self.elements.slots.note_write_at(raw, pos);
                }
                return Some(true);
            }
            ElementsKind::PackedValues(data)
                if pos == data.len() && data.len() < data.capacity() && data.len() < max =>
            {
                data.push(value);
                if value.is_gc_managed() {
                    self.elements.slots.note_write_at(raw, pos);
                }
                return Some(true);
            }
            ElementsKind::PackedI32(data)
                if pos == data.len()
                    && value.is_i32()
                    && data.len() < data.capacity()
                    && data.len() < max =>
            {
                data.push(value.as_i32_unchecked());
                return Some(true);
            }
            ElementsKind::PackedF64(data)
                if pos == data.len()
                    && value.is_number()
                    && data.len() < data.capacity()
                    && data.len() < max =>
            {
                data.push(value.as_f64().unwrap_or(f64::NAN));
                return Some(true);
            }
            _ => {}
        }
        self.fill_or_append_elem_slow(id, index, value)
    }

    #[cold]
    #[inline(never)]
    fn fill_or_append_elem_slow(
        &mut self,
        id: ElementsId,
        index: u32,
        value: Value,
    ) -> Option<bool> {
        if let Some(req) = elem_growth_request(&self.elements, id, index, value) {
            self.make_room_now(Some(req));
        }
        self.elements.fill_or_append_slow(id, index, value)
    }

    #[inline]
    pub(crate) fn set_elem_with_room(&mut self, id: ElementsId, index: u32, value: Value) -> bool {
        if let Some(req) = elem_growth_request(&self.elements, id, index, value) {
            self.make_room_now(Some(req));
        }
        self.elements.set_elem(id, index, value)
    }

    #[cfg(all(test, not(target_arch = "wasm32"), not(feature = "gc_zeal")))]
    pub(crate) fn reset_room_request(&mut self) {
        self.last_room_request = (0, 0);
    }
}
