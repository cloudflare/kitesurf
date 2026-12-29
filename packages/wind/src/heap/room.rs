// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Room requests and cell-table growth helpers for the Wasm allocator.
//! Kept apart from `heap.rs` so the heap module stays within its line budget.

use super::trim::for_arenas;
use super::{ElementsKind, GRANULE_BYTES, Heap, PAGE_GRANULES, UpvalueCell};
use crate::string::{BUFFER_PARENT, JsStringData, StringArena, Text, TextView, VIEW_CACHED_LEN};
use crate::value::{ElementsId, ObjectId, StringId, UpvalId, Value};

/// Minimum growth step once the cell slab reaches twice this size (256 KiB), keeping small
/// programs from doubling to 2 MiB when they only need a few pages above 1 MiB.
const MIN_STEP_GRANULES: usize = 128 * 1024 / GRANULE_BYTES;
/// The slab grows by an eighth of its length up to 2 MiB. Small steps limit unused tail
/// room while the allocator extends the slab in place at the top of Wasm linear memory.
const MAX_GROWTH_GRANULES: usize = 2 * 1024 * 1024 / GRANULE_BYTES;
/// The base address of the cell table, or zero before its first growth. The allocator uses
/// this hint to keep the table at the top of Wasm linear memory.
pub static CELL_TABLE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
/// True once an embedder allocator queries the top-block hooks. Allocators without top-block
/// support (such as dlmalloc) must skip room-request reallocs and use doubling growth instead.
static TOP_TABLE_ALLOCATOR: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
/// Returns the cell table's last known base address, or zero before its first growth,
/// for the Wasm allocator to recognize the block that stays at the top of memory.
pub fn cell_table_hint() -> usize {
    TOP_TABLE_ALLOCATOR.store(true, core::sync::atomic::Ordering::Relaxed);
    CELL_TABLE.load(core::sync::atomic::Ordering::Relaxed)
}
/// Clears the cell-table hint when the table is released so a reused address is not mistaken
/// for a new cell table by the Wasm allocator.
pub fn clear_cell_table_hint() {
    CELL_TABLE.store(0, core::sync::atomic::Ordering::Release);
}
/// Clears `CELL_TABLE` only if it still equals `expected_ptr`, preventing a secondary `Heap`
/// drop from clearing another live `Heap`'s top-block hint.
pub fn clear_cell_table_hint_if(expected_ptr: usize) -> bool {
    use core::sync::atomic::Ordering::{AcqRel, Acquire};
    expected_ptr != 0
        && CELL_TABLE
            .compare_exchange(expected_ptr, 0, AcqRel, Acquire)
            .is_ok()
}
/// Claims or updates `CELL_TABLE` via CAS from `prev_ptr` (or `0`) without clobbering another
/// live heap's cell-table hint.
pub(crate) fn claim_cell_table_hint(prev_ptr: usize, new_ptr: usize) -> bool {
    use core::sync::atomic::Ordering::{AcqRel, Acquire};
    new_ptr != 0
        && ((prev_ptr != 0
            && CELL_TABLE
                .compare_exchange(prev_ptr, new_ptr, AcqRel, Acquire)
                .is_ok())
            || CELL_TABLE
                .compare_exchange(0, new_ptr, AcqRel, Acquire)
                .is_ok())
}
static ROOM_PTR: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static ROOM_OLD: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static ROOM_NEW: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
/// Returns and clears the pending `(ptr, old_bytes, new_bytes)` room request for an upcoming
/// arena growth so the Wasm allocator can slide the cell table up only when needed.
pub fn take_room_request() -> Option<(usize, usize, usize)> {
    TOP_TABLE_ALLOCATOR.store(true, core::sync::atomic::Ordering::Relaxed);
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
    cell_table_ptr: &mut usize,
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
        let _ = (cells, cell_table_ptr, last_room_request, req);
    }
    #[cfg(target_arch = "wasm32")]
    {
        if !TOP_TABLE_ALLOCATOR.load(core::sync::atomic::Ordering::Relaxed) {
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
        let ord = core::sync::atomic::Ordering::Relaxed;
        ROOM_PTR.store(ptr & !1, ord);
        ROOM_OLD.store(old_bytes, ord);
        ROOM_NEW.store(new_bytes, ord);
        if cap > cells.len() {
            cells.shrink_to(cap - 1);
        } else {
            cells.reserve_exact(PAGE_GRANULES as usize);
        }
        ROOM_NEW.store(0, ord);
        let after = cells.as_ptr() as usize;
        if claim_cell_table_hint(*cell_table_ptr, after) {
            *cell_table_ptr = after;
        }
    }
}

#[cold]
#[inline(never)]
fn ensure_growth_room_parts(
    cells: &mut Vec<[u64; 2]>,
    cell_table_ptr: &mut usize,
    strings: &mut StringArena,
    last_room_request: &mut (usize, usize),
    ptr: usize,
    old_bytes: usize,
    new_bytes: usize,
) {
    strings.clear_large_view();
    *last_room_request = (0, 0);
    make_room_in_cells(
        cells,
        cell_table_ptr,
        last_room_request,
        Some((ptr, old_bytes, new_bytes)),
    );
}

/// Doubles small slabs up to 256 KiB (and any slab without a top-block allocator), then adds
/// a page-aligned eighth clamped to 128 KiB..2 MiB while growing in place at top of memory.
pub(super) fn growth(len: usize, additional: usize) -> usize {
    let step = if len < 2 * MIN_STEP_GRANULES
        || (cfg!(target_arch = "wasm32")
            && !TOP_TABLE_ALLOCATOR.load(core::sync::atomic::Ordering::Relaxed))
    {
        len
    } else {
        (len / 8)
            .clamp(MIN_STEP_GRANULES, MAX_GROWTH_GRANULES)
            .next_multiple_of(PAGE_GRANULES as usize)
    };
    step.max(additional)
}

const LARGE_ROOM_MIN: usize = 128 * 1024;
/// Capacity thresholds at half of `LARGE_ROOM_MIN` so doubling only checks room once the
/// grown buffer reaches 128 KiB, keeping small-array growth off the room-request path.
const LARGE_VALUES_ROOM_CAP: usize = LARGE_ROOM_MIN / (2 * core::mem::size_of::<Value>());
const LARGE_I32_ROOM_CAP: usize = LARGE_ROOM_MIN / (2 * core::mem::size_of::<i32>());
const LARGE_F64_ROOM_CAP: usize = LARGE_ROOM_MIN / (2 * core::mem::size_of::<f64>());
const LARGE_PROMOTE_MIN_LEN: u32 = (LARGE_ROOM_MIN / core::mem::size_of::<Value>() - 1) as u32;
/// Cap on the 6x AST-init parse-room floor, matching `AstArena::reserve_for_source`'s
/// adaptive cap so huge lazy-parsed bundles do not over-slide `Heap::cells`.
const AST_INIT_ROOM: usize = 1280 * 1024;

pub(super) fn parse_room_bytes(source_len: usize, cells_bytes: usize) -> usize {
    if source_len < LARGE_ROOM_MIN {
        return 0;
    }
    let gate = source_len.saturating_mul(2);
    if cells_bytes < gate {
        return 0;
    }
    gate.max(source_len.saturating_mul(6).min(AST_INIT_ROOM))
        .min(cells_bytes)
}

fn string_flatten_room(strings: &StringArena, id: StringId) -> usize {
    if !id.is_gc_managed() {
        return 0;
    }
    let len = match strings.get(id) {
        Some(JsStringData::Rope { len, .. }) => *len as usize,
        Some(JsStringData::Slice { parent, len, .. }) if parent.is_gc_managed() => *len as usize,
        _ => return 0,
    };
    if strings.is_utf16(id) {
        len.saturating_mul(3)
    } else {
        len
    }
}

fn parse_text_room(strings: &StringArena, id: StringId) -> usize {
    if !id.is_gc_managed() {
        return 0;
    }
    let Some(data) = strings.get(id) else {
        return 0;
    };
    let zero_copy = match data {
        JsStringData::AsciiShort { .. }
        | JsStringData::AsciiLong { .. }
        | JsStringData::Slice {
            parent: StringId::EMPTY,
            ..
        } => true,
        JsStringData::Slice { parent, .. } if data.is_ascii() => {
            strings.get(*parent).is_some_and(|p| {
                matches!(
                    p,
                    JsStringData::AsciiShort { .. }
                        | JsStringData::AsciiLong { .. }
                        | JsStringData::Slice {
                            parent: StringId::EMPTY,
                            ..
                        }
                )
            })
        }
        _ => false,
    };
    if zero_copy {
        return 0;
    }
    let len = data.len() as usize;
    if data.is_ascii() {
        len
    } else {
        len.saturating_mul(4)
    }
}

fn string_view_room(strings: &StringArena, id: StringId, wide: bool) -> usize {
    if !id.is_gc_managed() {
        return 0;
    }
    let Some(data) = strings.get(id) else {
        return 0;
    };
    let len = data.len() as usize;
    if len < VIEW_CACHED_LEN {
        return 0;
    }
    let fast_ok = match data {
        JsStringData::AsciiShort { .. } | JsStringData::AsciiLong { .. } => !wide,
        JsStringData::Latin1 { .. } => !wide && data.is_ascii(),
        JsStringData::Utf16 { .. } => true,
        JsStringData::Slice { parent, .. } if *parent == StringId::EMPTY => !wide,
        JsStringData::Slice { parent, .. } if *parent == BUFFER_PARENT => !wide && data.is_ascii(),
        JsStringData::Slice { parent, .. } if !wide && data.is_ascii() => {
            strings.get(*parent).is_some_and(|p| {
                matches!(
                    p,
                    JsStringData::AsciiLong { .. }
                        | JsStringData::Slice {
                            parent: StringId::EMPTY,
                            ..
                        }
                        | JsStringData::Latin1 { .. }
                )
            })
        }
        _ => false,
    };
    if fast_ok {
        return 0;
    }
    let flat = string_flatten_room(strings, id);
    let view = if strings.has_cached_view(id) {
        0
    } else {
        len.saturating_mul(2)
    };
    flat.saturating_add(view)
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

/// Applies one dense append or promotion inside `with_mut_at`, requesting room below `cells`
/// only when an existing buffer is already large enough for the next allocation to hit 128 KiB.
#[inline(always)]
fn grow_kind(
    kind: &mut ElementsKind,
    len: u32,
    value: Value,
    cells: &mut Vec<[u64; 2]>,
    cell_table_ptr: &mut usize,
    strings: &mut StringArena,
    last_room: &mut (usize, usize),
) -> Value {
    match kind {
        ElementsKind::Sparse(_) => return Value::EMPTY,
        ElementsKind::Empty if value.is_i32() => {
            *kind = ElementsKind::InlineI32 {
                len: 1,
                data: [value.as_i32_unchecked(), 0, 0],
            };
        }
        ElementsKind::Empty if !value.is_empty() => {
            *kind = ElementsKind::InlineValue(value);
        }
        ElementsKind::Empty => {
            let mut data = Vec::with_capacity(4);
            data.push(value);
            *kind = ElementsKind::PackedValues(data);
        }
        ElementsKind::InlineI32 { len: n, data } if value.is_i32() && *n < 3 => {
            data[usize::from(*n)] = value.as_i32_unchecked();
            *n += 1;
        }
        ElementsKind::InlineI32 { len: n, data } if value.is_i32() => {
            let mut converted = Vec::with_capacity(4);
            converted.extend_from_slice(ElementsKind::inline_i32_slice(*n, data));
            converted.push(value.as_i32_unchecked());
            *kind = ElementsKind::PackedI32(converted);
        }
        ElementsKind::InlineValue(first) if first.is_number() && value.is_number() => {
            let mut converted = Vec::with_capacity(4);
            converted.push(first.as_f64().unwrap_or(f64::NAN));
            converted.push(value.as_f64().unwrap_or(f64::NAN));
            *kind = ElementsKind::PackedF64(converted);
        }
        ElementsKind::InlineValue(first) if !value.is_empty() => {
            let mut converted = Vec::with_capacity(4);
            converted.push(*first);
            converted.push(value);
            *kind = ElementsKind::PackedValues(converted);
        }
        ElementsKind::PackedValues(data) => {
            let cap = data.capacity();
            if cap >= LARGE_VALUES_ROOM_CAP && data.len() == cap {
                let old = cap.saturating_mul(core::mem::size_of::<Value>());
                ensure_growth_room_parts(
                    cells,
                    cell_table_ptr,
                    strings,
                    last_room,
                    data.as_ptr() as usize,
                    old,
                    old.saturating_mul(2),
                );
            }
            data.push(value);
        }
        ElementsKind::PackedI32(data) if value.is_i32() => {
            let cap = data.capacity();
            if cap >= LARGE_I32_ROOM_CAP && data.len() == cap {
                let old = cap.saturating_mul(core::mem::size_of::<i32>());
                ensure_growth_room_parts(
                    cells,
                    cell_table_ptr,
                    strings,
                    last_room,
                    data.as_ptr() as usize,
                    old,
                    old.saturating_mul(2),
                );
            }
            data.push(value.as_i32_unchecked());
        }
        ElementsKind::PackedF64(data) if value.is_number() => {
            let cap = data.capacity();
            let next = if cap < 16 {
                16
            } else if cap < 64 {
                64
            } else {
                cap.saturating_mul(2)
            };
            let target = next.min(crate::builtins::MAX_DENSE_ARRAY_LEN as usize);
            if cap >= LARGE_F64_ROOM_CAP && data.len() == cap {
                ensure_growth_room_parts(
                    cells,
                    cell_table_ptr,
                    strings,
                    last_room,
                    data.as_ptr() as usize,
                    cap.saturating_mul(core::mem::size_of::<f64>()),
                    target.saturating_mul(core::mem::size_of::<f64>()),
                );
            }
            data.reserve_exact(target.saturating_sub(data.len()));
            data.push(value.as_f64().unwrap_or(f64::NAN));
        }
        other => {
            if len >= LARGE_PROMOTE_MIN_LEN {
                let bytes = (len as usize)
                    .saturating_add(1)
                    .saturating_mul(core::mem::size_of::<Value>());
                ensure_growth_room_parts(cells, cell_table_ptr, strings, last_room, 0, 0, bytes);
            }
            other.set(len, value);
        }
    }
    Value::from_i32((len + 1) as i32)
}

impl Heap {
    fn publish_cell_table(&mut self, ptr: usize) {
        if claim_cell_table_hint(self.cell_table_ptr, ptr) {
            self.cell_table_ptr = ptr;
        }
    }

    pub(super) fn reserve_granules(&mut self, additional: usize) {
        let len = self.cells.len();
        if len + additional > self.cells.capacity() {
            self.strings.clear_large_view();
            let add = growth(len, additional);
            // Publish the hint only once `cells` reaches the 256 KiB top-block threshold so
            // pre-promotion code sees `cell_table_hint() == 0` while `promote_top` still hits.
            if (len + add) * GRANULE_BYTES >= 256 * 1024 {
                let hint = self.cells.as_ptr() as usize;
                self.publish_cell_table(hint);
            }
            self.cells.reserve_exact(add);
            if self.cells.capacity() * GRANULE_BYTES >= 256 * 1024 {
                let current = self.cells.as_ptr() as usize;
                self.publish_cell_table(current);
            }
        }
    }

    pub(crate) fn make_room_below_table(&mut self, req: Option<(usize, usize, usize)>) {
        make_room_in_cells(
            &mut self.cells,
            &mut self.cell_table_ptr,
            &mut self.last_room_request,
            req,
        );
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
        ensure_growth_room_parts(
            &mut self.cells,
            &mut self.cell_table_ptr,
            &mut self.strings,
            &mut self.last_room_request,
            ptr,
            old_bytes,
            new_bytes,
        );
    }

    /// Appends one element in place when capacity and kind fit, keeping small-array growth on
    /// the direct path and reserving room below `cells` only before large dense allocations.
    #[inline(always)]
    pub(crate) fn push_element(&mut self, id: ElementsId, value: Value) -> Value {
        self.elements.assert_mutable(id);
        let raw = id.raw();
        let max = crate::builtins::MAX_DENSE_ARRAY_LEN as usize;
        let Some(slot) = self.elements.slots.slot_mut(raw) else {
            return Value::EMPTY;
        };
        let pushed = match slot {
            ElementsKind::PackedI32(data)
                if value.is_i32() && data.len() < data.capacity() && data.len() < max =>
            {
                data.push(value.as_i32_unchecked());
                Value::from_i32(data.len() as i32)
            }
            ElementsKind::PackedF64(data)
                if value.is_number() && data.len() < data.capacity() && data.len() < max =>
            {
                data.push(value.as_f64().unwrap_or(f64::NAN));
                Value::from_i32(data.len() as i32)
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
                Value::from_i32(len)
            }
            ElementsKind::Sparse(_) => return Value::EMPTY,
            _ => return self.push_element_grow(id, value),
        };
        self.elements.bump_layout_epoch();
        pushed
    }

    #[inline(never)]
    fn push_element_grow(&mut self, id: ElementsId, value: Value) -> Value {
        let len = self.elements.len(id);
        if len >= crate::builtins::MAX_DENSE_ARRAY_LEN {
            return Value::EMPTY;
        }
        let Self {
            elements,
            cells,
            strings,
            last_room_request,
            cell_table_ptr,
            ..
        } = self;
        elements
            .with_mut_at(id, len, |kind| {
                grow_kind(
                    kind,
                    len,
                    value,
                    cells,
                    cell_table_ptr,
                    strings,
                    last_room_request,
                )
            })
            .unwrap_or(Value::EMPTY)
    }

    /// Writes or appends an element in place when capacity and kind fit, reserving room below
    /// `cells` only before large dense allocations or promotions so large arrays stay below it.
    #[inline(always)]
    pub(crate) fn fill_or_append_element(
        &mut self,
        id: ElementsId,
        index: u32,
        value: Value,
    ) -> Option<bool> {
        self.elements.assert_mutable(id);
        let raw = id.raw();
        let pos = index as usize;
        let max = crate::builtins::MAX_DENSE_ARRAY_LEN as usize;
        let fast = match self.elements.slots.slot_mut(raw)? {
            ElementsKind::PackedValues(data) if pos < data.len() => {
                data[pos] = value;
                if value.is_gc_managed() {
                    self.elements.slots.note_write_at(raw, pos);
                }
                true
            }
            ElementsKind::PackedValues(data)
                if pos == data.len() && data.len() < data.capacity() && data.len() < max =>
            {
                data.push(value);
                if value.is_gc_managed() {
                    self.elements.slots.note_write_at(raw, pos);
                }
                true
            }
            ElementsKind::PackedI32(data)
                if pos == data.len()
                    && value.is_i32()
                    && data.len() < data.capacity()
                    && data.len() < max =>
            {
                data.push(value.as_i32_unchecked());
                true
            }
            ElementsKind::PackedF64(data)
                if pos == data.len()
                    && value.is_number()
                    && data.len() < data.capacity()
                    && data.len() < max =>
            {
                data.push(value.as_f64().unwrap_or(f64::NAN));
                true
            }
            _ => false,
        };
        if fast {
            self.elements.bump_layout_epoch();
            return Some(true);
        }
        self.fill_or_append_element_slow(id, index, value)
    }

    #[inline(never)]
    fn fill_or_append_element_slow(
        &mut self,
        id: ElementsId,
        index: u32,
        value: Value,
    ) -> Option<bool> {
        let len = self.elements.len(id);
        if index > len {
            return None;
        }
        if index == len {
            let pushed = self.push_element_grow(id, value);
            return (!pushed.is_empty()).then_some(true);
        }
        if len >= LARGE_PROMOTE_MIN_LEN {
            self.ensure_promote_room(id, len, value);
        }
        Some(self.elements.set_elem(id, index, value))
    }

    #[cold]
    #[inline(never)]
    fn ensure_promote_room(&mut self, id: ElementsId, len: u32, value: Value) {
        let promotes = match self.elements.get(id) {
            Some(ElementsKind::PackedI32(_)) => !value.is_i32(),
            Some(ElementsKind::PackedF64(_)) => !value.is_number(),
            _ => false,
        };
        if promotes {
            let bytes = (len as usize)
                .saturating_add(1)
                .saturating_mul(core::mem::size_of::<Value>());
            self.ensure_growth_room_below(0, 0, bytes);
        }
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

    /// Reserves room below `Heap::cells` before a large parse when `cells` is at least twice the
    /// source, covering the initial AST reservation up to `AST_INIT_ROOM` without over-sliding.
    pub(crate) fn ensure_parse_room(&mut self, source_len: usize) {
        let cells_bytes = self.cells.capacity().saturating_mul(GRANULE_BYTES);
        let need = parse_room_bytes(source_len, cells_bytes);
        if need > 0 {
            self.ensure_room_below(need);
        }
    }

    pub(crate) fn ensure_parse_text_room(&mut self, id: StringId) {
        let need = parse_text_room(&self.strings, id);
        if need >= LARGE_ROOM_MIN {
            self.ensure_room_below(need);
        }
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn ensure_string_flatten_room(&mut self, id: StringId) {
        let need = string_flatten_room(&self.strings, id);
        if need >= LARGE_ROOM_MIN {
            self.ensure_room_below(need);
        }
    }

    /// Lends a regex view of `id`, reserving room below `Heap::cells` only on the cold slow path.
    /// Keeps the fast ASCII and UTF-16 match path free of extra string-table lookups.
    #[inline(always)]
    pub(crate) fn with_string_view<T>(
        &mut self,
        id: StringId,
        wide: bool,
        read: impl FnOnce(TextView<'_>) -> T,
    ) -> T {
        if let Some(view) = self.strings.fast_view(id, wide) {
            return read(view);
        }
        let mut read = Some(read);
        self.with_string_view_slow(id, wide, &mut |view| {
            read.take().expect("with_string_view_slow calls once")(view)
        })
    }

    #[cold]
    #[inline(never)]
    fn with_string_view_slow<T>(
        &mut self,
        id: StringId,
        wide: bool,
        read: &mut dyn FnMut(TextView<'_>) -> T,
    ) -> T {
        self.ensure_string_view_room(id, wide);
        self.strings.with_view_slow(id, wide, read)
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn ensure_string_view_room(&mut self, id: StringId, wide: bool) {
        let need = string_view_room(&self.strings, id, wide);
        if need >= LARGE_ROOM_MIN {
            self.ensure_room_below(need);
        }
    }

    /// Reads one UTF-16 code unit, reserving room below `Heap::cells` only before rope flattening.
    /// Already-flat strings take `StringArena::text` directly with no extra length lookup.
    #[inline(always)]
    pub(crate) fn string_unit_at(&mut self, id: StringId, index: u32) -> Option<u16> {
        match self.strings.text(id) {
            Some(Text::Latin1(bytes)) => bytes.get(index as usize).copied().map(u16::from),
            Some(Text::Utf16(units)) => units.get(index as usize).copied(),
            Some(Text::Wide(wide)) => wide.unit_at(index),
            None => self.string_code_unit_for_index(id, index),
        }
    }

    /// Reads one UTF-16 unit from a non-flat string after making room below `Heap::cells` when
    /// flattening it would allocate at least `LARGE_ROOM_MIN` bytes.
    #[cold]
    #[inline(never)]
    pub(crate) fn string_code_unit_for_index(&mut self, id: StringId, index: u32) -> Option<u16> {
        self.ensure_string_flatten_room(id);
        self.strings.code_unit_for_index(id, index)
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn ensure_strings_slot_room(&mut self) {
        if let Some(req) = self.strings.dynamic.exact_growth_request() {
            self.last_room_request = (0, 0);
            self.make_room_below_table(Some(req));
        }
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn ensure_shapes_room(&mut self) {
        if let Some(req) = self.shapes.exact_growth_request() {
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
        if let Some((ptr, old, new)) = self.shapes.imminent_growth() {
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
