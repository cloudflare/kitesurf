// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Finds what is alive. A young collection takes every old value for alive and only reads the
//! old ones that were written to, because no others can refer to a young value.

use core::cell::RefCell;
use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::collections::FxHashMap;

use crate::heap::{
    Arena, ClosureData, Edges, ElementsKind, FLAG_CLEAN, FLAG_EXOTIC, FLAG_SHARED_ELEMENTS,
    FLAG_TRACE, GeneratorData, Heap, ObjHeader, ObjectKind, PromiseData, Trace, UpvalueCell,
    payload_index,
};
use crate::heap::upval_slab::UpvalSlab;
use crate::heap::promise::{
    PROMISE_INLINE_ADOPT, PROMISE_INLINE_FULFILLED, PROMISE_INLINE_PENDING,
    PROMISE_INLINE_THEN_FULFILL, PROMISE_SPILLED,
};
use crate::string::StringArena;
use crate::value::{ChunkId, ObjectId, ShapeId, StringId, SymbolId, UpvalId, Value};

use super::code::ReachedCode;

#[path = "filtered.rs"]
mod filtered;
pub(crate) use filtered::{FilteredEdges, revisit_generators};

const PLAIN_MASK: u64 = (0xFF << 16) | (FLAG_EXOTIC as u64) | (FLAG_TRACE as u64);
const PLAIN_ORDINARY: u64 = (ObjectKind::Ordinary as u64) << 16;
const PLAIN_ARRAY_MASK: u64 =
    (0xFF << 16) | (0xFF << 24) | (FLAG_EXOTIC as u64) | (FLAG_TRACE as u64);
const PLAIN_ARRAY: u64 = (ObjectKind::Array as u64) << 16;
const PLAIN_PROMISE: u64 = (ObjectKind::Promise as u64) << 16;
const PLAIN_CLOSURE: u64 = (ObjectKind::Closure as u64) << 16;
const PLAIN_GENERATOR: u64 = (ObjectKind::Generator as u64) << 16;

const NO_WAIT_ENTRY: u32 = u32::MAX;

/// Flat ephemeron waiting table: maps each unmarked WeakMap key to its newest entry index in
/// `entries`, avoiding a per-key heap `Vec`.
#[derive(Default)]
pub(super) struct WaitingTable {
    heads: FxHashMap<Value, u32>,
    entries: Vec<(Value, u32)>,
}

/// What a collection still has to look at, and the weak collections it came across. Those are
/// dealt with at the end, when it is known what has died.
pub(crate) struct Work {
    values: Vec<Value>,
    gray: Vec<u32>,
    upvalues: Vec<UpvalId>,
    pub(super) visited: usize,
    pub(crate) full: bool,
    /// Set while a full collection also finds out which code is alive.
    /// Otherwise all of it is, and its constants are among the roots.
    pub(super) code: Option<ReachedCode>,
    pub(super) waiting: Option<Box<WaitingTable>>,
    /// How many of `weak_maps` have been read. Marking comes back to them after it has read some
    /// code, and there can be more of them then.
    pub(super) maps_read: usize,
    // Last-marked prototype ids: [ordinary, array, promise, closure].
    // Kept fixed at four words so `Work` matches base size and swap stays out of line.
    last: [u32; 4],
    pub(crate) weak_maps: Vec<u32>,
    pub(crate) weak_sets: Vec<u32>,
    pub(crate) weak_refs: Vec<u32>,
    pub(super) registries: Vec<ObjectId>,
}

impl Edges for Work {
    #[inline]
    fn value(&mut self, value: Value) {
        if value.is_gc_managed() {
            self.values.push(value);
        }
    }

    #[inline]
    fn upvalue(&mut self, id: UpvalId) {
        self.upvalues.push(id);
    }

    /// Only a full collection finds out that a registered target died. The registry of a slot
    /// that was written to is not known in a young one, so it could not queue the cleanup.
    fn weak(&mut self, target: Value) {
        if !self.full {
            self.value(target);
        }
    }

    #[inline]
    fn code(&mut self, id: ChunkId) {
        if let Some(code) = &mut self.code {
            code.reach(id);
        }
    }

    fn code_name(&mut self, id: ChunkId) {
        if let Some(code) = &mut self.code {
            code.keep_name(id);
        }
    }
}

/// Drops the room of a list that a very large collection grew, so a young one keeps its own.
fn cap_list<T>(list: &mut Vec<T>) {
    if list.capacity() > 4096 {
        *list = Vec::new();
    }
}

/// An object like `document.all` has a second value. Either one can reach it after a weak map
/// has been read, so the entry waits for the usual one.
pub(super) fn waiting_key(key: Value) -> Value {
    key.as_object().map_or(key, Value::from_object)
}

impl Default for Work {
    fn default() -> Self {
        Self::new()
    }
}

impl Work {
    const fn new() -> Self {
        Self {
            values: Vec::new(),
            gray: Vec::new(),
            upvalues: Vec::new(),
            visited: 0,
            full: false,
            code: None,
            waiting: None,
            maps_read: 0,
            last: [0; 4],
            weak_maps: Vec::new(),
            weak_sets: Vec::new(),
            weak_refs: Vec::new(),
            registries: Vec::new(),
        }
    }

    /// Empties the lists for the next collection, keeping their room.
    #[inline(never)]
    pub(super) fn clear(&mut self) {
        self.values.clear();
        self.gray.clear();
        self.upvalues.clear();
        self.visited = 0;
        self.full = false;
        self.code = None;
        if let Some(waiting) = &mut self.waiting {
            waiting.heads.clear();
            waiting.entries.clear();
        }
        self.maps_read = 0;
        self.last = [0; 4];
        self.weak_maps.clear();
        self.weak_sets.clear();
        self.weak_refs.clear();
        self.registries.clear();
    }

    /// Empties the lists and drops any buffer that a very large collection grew.
    pub(crate) fn cap_retained(&mut self) {
        self.clear();
        cap_list(&mut self.values);
        cap_list(&mut self.gray);
        cap_list(&mut self.upvalues);
        cap_list(&mut self.weak_maps);
        cap_list(&mut self.weak_sets);
        cap_list(&mut self.weak_refs);
        cap_list(&mut self.registries);
        if self
            .waiting
            .as_ref()
            .is_some_and(|w| w.heads.capacity() > 4096 || w.entries.capacity() > 4096)
        {
            self.waiting = None;
        }
    }

    /// Gives back the room that a very large collection needed.
    pub(crate) fn trim(&mut self) {
        crate::heap::trim_list(&mut self.values);
        crate::heap::trim_list(&mut self.gray);
        crate::heap::trim_list(&mut self.upvalues);
        crate::heap::trim_list(&mut self.weak_maps);
        crate::heap::trim_list(&mut self.weak_sets);
        crate::heap::trim_list(&mut self.weak_refs);
        crate::heap::trim_list(&mut self.registries);
        if let Some(waiting) = &mut self.waiting {
            crate::heap::trim_map(&mut waiting.heads);
            crate::heap::trim_list(&mut waiting.entries);
        }
    }

    /// Records `(key, value)` in the flat waiting table.
    pub(super) fn wait_for_key(&mut self, key: Value, value: Value) {
        if !value.is_gc_managed() {
            return;
        }
        let table = self.waiting.get_or_insert_with(Box::default);
        let idx = u32::try_from(table.entries.len()).unwrap_or(NO_WAIT_ENTRY);
        // Skipping an entry would free a value that is still in use.
        assert!(idx != NO_WAIT_ENTRY, "too many waiting weak map entries");
        let older = table.heads.insert(waiting_key(key), idx);
        table.entries.push((value, older.unwrap_or(NO_WAIT_ENTRY)));
    }

    #[inline(always)]
    fn has_waiting(&self) -> bool {
        self.waiting.as_ref().is_some_and(|w| !w.heads.is_empty())
    }

    #[inline(always)]
    fn wake(&mut self, key: Value) {
        if self.has_waiting() {
            self.wake_slow(key);
        }
    }

    #[cold]
    #[inline(never)]
    fn wake_slow(&mut self, key: Value) {
        let Some(waiting) = &mut self.waiting else {
            return;
        };
        let Some(mut idx) = waiting.heads.remove(&waiting_key(key)) else {
            return;
        };
        while idx != NO_WAIT_ENTRY {
            let (value, prev) = waiting.entries[idx as usize];
            if value.is_gc_managed() {
                self.values.push(value);
            }
            idx = prev;
        }
    }

    fn note_weak(&mut self, id: ObjectId, header: &ObjHeader) {
        let payload = payload_index(header);
        match header.kind {
            ObjectKind::WeakMap => self.weak_maps.push(payload),
            ObjectKind::WeakSet => self.weak_sets.push(payload),
            ObjectKind::WeakRef => self.weak_refs.push(payload),
            ObjectKind::FinalizationRegistry => self.registries.push(id),
            _ => {}
        }
    }
}

#[inline(never)]
pub(super) fn add_roots(heap: &mut Heap, work: &mut Work, extra_roots: &[Value]) {
    for id in heap.begin_collection(work) {
        heap.mark_clean(id);
        let mut header = heap.header(id);
        scan(heap, work, id, &mut header);
        if work.values.len() >= 4096 {
            drain(heap, work);
        }
    }
    for roots in [heap.roots.values(), extra_roots, &heap.keep_during_job] {
        for &value in roots {
            work.value(value);
        }
    }
    hold_open_cells(heap, work);
    let symbols = &heap.symbols;
    for raw in symbols.candidates(work.full) {
        let id = SymbolId(raw + SymbolId::WELL_KNOWN_COUNT - 1);
        if symbols.get_raw(raw).is_some_and(|symbol| symbol.pinned) || heap.shapes.names_symbol(id)
        {
            work.value(Value::from_symbol(id));
        }
    }
}

/// The VM gives an open cell to the next closure that captures the variable, so it has to
/// outlive those that have it now. An old one stays anyway.
fn hold_open_cells(heap: &Heap, work: &mut Work) {
    let cells = &heap.upvalues;
    for raw in cells.candidates(work.full) {
        if cells.get_raw(raw).is_some_and(|cell| cell.is_open())
            && let Some(id) = UpvalId::from_raw(raw)
        {
            work.upvalue(id);
        }
    }
}

// Keeps the active work list at a constant static address below Wasm minimum memory so
// TurboFan omits bounds checks on work-stack header traffic during marking.
crate::platform::wind_local! {
    static MARK_WORK: RefCell<Work> = const { RefCell::new(Work::new()) };
}

// Keeps the whole-struct swap out of `drain` so marking avoids extra stack/heap traffic
// and code bloat on entry, exit, and unwind.
#[inline(never)]
fn swap_work(a: &mut Work, b: &mut Work) {
    core::mem::swap(a, b);
}

// Swaps the caller's work list back out of `MARK_WORK` on unwind so panics never leave
// retained buffers stranded in the thread-local slot.
struct RestoreWork<'a> {
    slot: &'a mut Work,
    caller: &'a mut Work,
}

impl Drop for RestoreWork<'_> {
    fn drop(&mut self) {
        swap_work(self.slot, self.caller);
    }
}

enum Pending {
    Scan(ObjectId),
    String(StringId),
    Other(Value),
}

enum PopOutcome {
    Object(u32),
    Continue,
    Pending(Pending),
}

#[inline(never)]
pub(super) fn drain(heap: &mut Heap, work: &mut Work) {
    MARK_WORK.with(|slot| {
        let mut guard = slot.borrow_mut();
        swap_work(&mut guard, work);
        let restore = RestoreWork {
            slot: &mut guard,
            caller: work,
        };
        if restore.slot.full && heap.cells.len() >= MIN_PREFETCH_GRANULES {
            drain_full_in(heap, restore.slot);
        } else {
            drain_in(heap, restore.slot);
        }
    });
}

fn drain_prepare(work: &mut Work) {
    if work.values.capacity() == 0 {
        work.values.reserve(256);
    }
    if work.gray.capacity() == 0 {
        work.gray.reserve(256);
    }
}

/// Returns false when both worklists are empty and the caller should stop draining.
fn drain_after_batch(
    heap: &mut Heap,
    work: &mut Work,
    newly_old: i64,
    visited: usize,
    pending: Option<Pending>,
) -> bool {
    heap.became_old += newly_old;
    work.visited += visited;
    if let Some(pending) = pending {
        match pending {
            Pending::Scan(id) => {
                let mut header = heap.read_header_raw(id.raw());
                scan(heap, work, id, &mut header);
            }
            Pending::String(id) => mark_string_fast(&mut heap.strings, work, id),
            Pending::Other(value) => mark_other(heap, work, value),
        }
        return true;
    }
    while let Some(id) = work.upvalues.pop() {
        if let Some(cell) = heap.upvalues.settle(id.raw()) {
            cell.trace(work);
        }
    }
    !(work.values.is_empty() && work.gray.is_empty())
}

#[inline(always)]
fn drain_in(heap: &mut Heap, work: &mut Work) {
    drain_loop::<false>(heap, work);
}

#[inline(never)]
fn drain_full_in(heap: &mut Heap, work: &mut Work) {
    #[cfg(target_arch = "x86_64")]
    drain_loop_full_x86(heap, work);
    #[cfg(not(target_arch = "x86_64"))]
    drain_loop::<true>(heap, work);
}

#[inline(always)]
fn drain_loop<const FULL: bool>(heap: &mut Heap, work: &mut Work) {
    drain_prepare(work);
    loop {
        let (newly_old, visited, pending) = {
            let Heap {
                cells,
                page_class,
                marks,
                strings,
                elements,
                promises,
                closures,
                generators,
                upvalues,
                upval_lists,
                ..
            } = heap;
            let (str_clean, str_compound) = strings.mark_parts();
            let (elem_clean, elem_has_values, elem_slots) = elements.mark_parts();
            drain_fast::<FULL>(
                cells.as_mut_slice(),
                page_class.as_slice(),
                marks.words_mut(),
                str_clean,
                str_compound,
                elem_clean,
                elem_has_values,
                elem_slots,
                promises,
                closures,
                generators,
                upvalues,
                upval_lists,
                work,
            )
        };
        if !drain_after_batch(heap, work, newly_old, visited, pending) {
            return;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn drain_loop_full_x86(heap: &mut Heap, work: &mut Work) {
    drain_prepare(work);
    loop {
        let (newly_old, visited, pending) = {
            let Heap {
                cells,
                page_class,
                marks,
                strings,
                elements,
                promises,
                closures,
                generators,
                upvalues,
                upval_lists,
                ..
            } = heap;
            let (str_clean, str_compound) = strings.mark_parts();
            let (elem_clean, elem_has_values, elem_slots) = elements.mark_parts();
            drain_fast_full_x86(
                cells.as_mut_slice(),
                page_class.as_slice(),
                marks.words_mut(),
                str_clean,
                str_compound,
                elem_clean,
                elem_has_values,
                elem_slots,
                promises,
                closures,
                generators,
                upvalues,
                upval_lists,
                work,
            )
        };
        if !drain_after_batch(heap, work, newly_old, visited, pending) {
            return;
        }
    }
}

#[inline(always)]
fn mark_other(heap: &mut Heap, work: &mut Work, value: Value) {
    if let Some(id) = value.as_bigint() {
        heap.bigints.settle(id.raw());
    } else if let Some(raw) = value.as_symbol().and_then(Heap::symbol_slot)
        && let Some(symbol) = heap.symbols.settle(raw)
    {
        symbol.trace(work);
        work.wake(value);
    }
}

#[inline(always)]
fn push_gray(gray: &mut Vec<u32>, next: &mut u32, raw: u32) {
    if *next != 0 {
        gray.push(*next);
    }
    *next = raw;
}

#[inline(always)]
fn bit_contains(words: &[u64], index: u32) -> bool {
    words
        .get((index >> 6) as usize)
        .is_some_and(|&word| (word >> (index & 63)) & 1 != 0)
}

#[inline(always)]
fn mark_string_slot(str_clean: &mut [u64], str_compound: &[u64], id: StringId) -> bool {
    let Some(slot) = StringArena::raw_id(id) else {
        return true;
    };
    let Some(word) = str_clean.get_mut((slot >> 6) as usize) else {
        return true;
    };
    let prev = *word;
    let bit = 1u64 << (slot & 63);
    if prev & bit != 0 {
        return true;
    }
    if !str_compound.is_empty() && bit_contains(str_compound, slot) {
        return false;
    }
    *word = prev | bit;
    true
}

#[inline(always)]
fn pop_value_to_mark(
    cells: &[[u64; 2]],
    marks: &mut [u64],
    str_clean: &mut [u64],
    str_compound: &[u64],
    value: Value,
) -> PopOutcome {
    if let Some(id) = value.as_object() {
        let raw = id.raw();
        let Some(word) = marks.get_mut((raw >> 6) as usize) else {
            return PopOutcome::Continue;
        };
        let prev = *word;
        let bit = 1u64 << (raw & 63);
        if prev & bit != 0 {
            return PopOutcome::Continue;
        }
        let Some(cell) = cells.get(raw as usize + 1) else {
            return PopOutcome::Continue;
        };
        let kind = ((cell[1] >> 16) & 0xFF) as u8;
        if kind == ObjectKind::Free.as_u8() {
            return PopOutcome::Continue;
        }
        *word = prev | bit;
        return PopOutcome::Object(raw);
    }
    if let Some(id) = value.as_string() {
        if mark_string_slot(str_clean, str_compound, id) {
            return PopOutcome::Continue;
        }
        return PopOutcome::Pending(Pending::String(id));
    }
    PopOutcome::Pending(Pending::Other(value))
}

#[inline(always)]
pub(super) fn push_slot_words(
    marks: &mut [u64],
    str_clean: &mut [u64],
    str_compound: &[u64],
    work: &mut Work,
    next: &mut u32,
    value: Value,
) {
    if !value.is_gc_managed() {
        return;
    }
    if let Some(id) = value.as_object() {
        let raw = id.raw();
        if let Some(word) = marks.get_mut((raw >> 6) as usize) {
            let prev = *word;
            let bit = 1u64 << (raw & 63);
            if prev & bit == 0 {
                *word = prev | bit;
                push_gray(&mut work.gray, next, raw);
            }
        }
    } else if let Some(id) = value.as_string() {
        if !mark_string_slot(str_clean, str_compound, id) {
            work.values.push(value);
        }
    } else {
        work.values.push(value);
    }
}

#[inline(always)]
pub(super) fn mark_proto_words(
    marks: &mut [u64],
    gray: &mut Vec<u32>,
    next: &mut u32,
    cached: &mut u32,
    proto: u32,
) {
    if proto == 0 || proto == *cached {
        return;
    }
    let Some(word) = marks.get_mut((proto >> 6) as usize) else {
        *cached = proto;
        return;
    };
    let prev = *word;
    let bit = 1u64 << (proto & 63);
    *cached = proto;
    if prev & bit == 0 {
        *word = prev | bit;
        push_gray(gray, next, proto);
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
pub(super) fn scan_plain_fast(
    cells: &[[u64; 2]],
    marks: &mut [u64],
    str_clean: &mut [u64],
    str_compound: &[u64],
    work: &mut Work,
    next: &mut u32,
    cached: &mut u32,
    index: usize,
    word0: u64,
    word3: u64,
) {
    mark_proto_words(marks, &mut work.gray, next, cached, (word0 >> 32) as u32);
    let first_slot = index + 2;
    let end_slot = first_slot + (((word3 >> 24) & 0xFF) as usize) / 2;
    let slots = cells.get(first_slot..end_slot).unwrap_or(&[]);
    for &bits in slots.as_flattened() {
        push_slot_words(marks, str_clean, str_compound, work, next, Value(bits));
    }
}

#[inline(never)]
fn scan_elements_slots(
    elem_slots: &[Option<ElementsKind>],
    elements_id: u32,
    marks: &mut [u64],
    str_clean: &mut [u64],
    str_compound: &[u64],
    work: &mut Work,
    next: &mut u32,
) {
    let Some(kind) = elem_slots
        .get(elements_id as usize)
        .and_then(Option::as_ref)
    else {
        return;
    };
    match kind {
        ElementsKind::PackedValues(values) => {
            for &value in values {
                push_slot_words(marks, str_clean, str_compound, work, next, value);
            }
        }
        ElementsKind::InlineValue(value) => {
            push_slot_words(marks, str_clean, str_compound, work, next, *value);
        }
        ElementsKind::Sparse(map) => {
            for &value in map.values() {
                push_slot_words(marks, str_clean, str_compound, work, next, value);
            }
        }
        _ => {}
    }
}

#[cold]
#[inline(never)]
fn mark_shared_owner_slow(marks: &mut [u64], gray: &mut Vec<u32>, owner: u32) {
    if let Some(word) = marks.get_mut((owner >> 6) as usize)
        && *word & (1u64 << (owner & 63)) == 0
    {
        *word |= 1u64 << (owner & 63);
        gray.push(owner);
    }
}

#[allow(clippy::too_many_arguments)]
#[cold]
#[inline(never)]
fn scan_overflow_cold(
    cells: &[[u64; 2]],
    page_class: &[u8],
    marks: &mut [u64],
    str_clean: &mut [u64],
    str_compound: &[u64],
    work: &mut Work,
    next: &mut u32,
    aux: u32,
) {
    if let Some(range) = Heap::overflow_granule_range(page_class, aux)
        && let Some(slots) = cells.get(range)
    {
        for &bits in slots.as_flattened() {
            push_slot_words(marks, str_clean, str_compound, work, next, Value(bits));
        }
    }
}

#[inline(always)]
pub(super) fn push_obj_raw(marks: &mut [u64], gray: &mut Vec<u32>, next: &mut u32, raw: u32) {
    if raw == 0 {
        return;
    }
    if let Some(word) = marks.get_mut((raw >> 6) as usize) {
        let prev = *word;
        let bit = 1u64 << (raw & 63);
        if prev & bit == 0 {
            *word = prev | bit;
            push_gray(gray, next, raw);
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn scan_promise_fast(
    marks: &mut [u64],
    str_clean: &mut [u64],
    str_compound: &[u64],
    promises: &mut Arena<PromiseData>,
    work: &mut Work,
    next: &mut u32,
    word0: u64,
    word3: u64,
    payload: u64,
) {
    mark_proto_words(
        marks,
        &mut work.gray,
        next,
        &mut work.last[2],
        (word0 >> 32) as u32,
    );
    let tag = (word3 >> 32) as u32;
    if tag >= PROMISE_INLINE_THEN_FULFILL {
        push_obj_raw(marks, &mut work.gray, next, payload as u32);
        push_obj_raw(marks, &mut work.gray, next, (payload >> 32) as u32);
    } else if tag >= PROMISE_INLINE_ADOPT {
        push_obj_raw(marks, &mut work.gray, next, payload as u32);
    } else if tag == PROMISE_INLINE_FULFILLED {
        push_slot_words(
            marks,
            str_clean,
            str_compound,
            work,
            next,
            Value::from_bits(payload),
        );
    } else if tag == PROMISE_SPILLED
        && let Some(promise) = promises.settle(payload as u32)
    {
        promise.trace(work);
    }
}

const BATCH_LEN: usize = 8;
const MIN_BATCH_LEN: usize = 4;
// Two MiB of cells overflows per-core L2 cache; smaller heaps stay on the unbatched drain.
// Keeping small collections off prefetch_batch avoids call and copy overhead on L2 hits.
const MIN_PREFETCH_GRANULES: usize = 2 * 1024 * 1024 / crate::heap::GRANULE_BYTES;

// Tiny out-of-line burst with no register spills or data-dependent branches so all 8 objects'
// header loads issue concurrently inside the CPU's reorder buffer.
#[inline(never)]
fn prefetch_batch(cells: &[[u64; 2]], batch: &[u32], last_proto: u32) -> (u64, u64) {
    let expected = u64::from(last_proto) << 32;
    let mut proto_diff = 0u64;
    let mut and3 = u64::MAX;
    for &raw in batch {
        let index = raw as usize;
        if let Some([first, second]) = cells.get(index..index + 2) {
            proto_diff |= first[0] ^ expected;
            and3 &= second[1];
        }
    }
    (proto_diff >> 32, and3)
}

#[cfg(target_arch = "x86_64")]
const PREFETCH_RING_LEN: usize = 16;
#[cfg(target_arch = "x86_64")]
const PREFETCH_RING_MASK: usize = PREFETCH_RING_LEN - 1;

// Touching granule +0 and +2 covers both cache lines of every 48-byte Class1 cell
// without wasting a second line when the cell fits within one 64-byte line.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn prefetch_object(cells: &[[u64; 2]], raw: u32) {
    let index = raw as usize;
    if let Some([first, _, slots]) = cells.get(index..index + 3) {
        crate::platform::prefetch_read(first);
        crate::platform::prefetch_read(slots);
    } else if let Some(first) = cells.get(index) {
        crate::platform::prefetch_read(first);
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn scan_marked_object<const FULL: bool>(
    cells: &mut [[u64; 2]],
    page_class: &[u8],
    marks: &mut [u64],
    str_clean: &mut [u64],
    str_compound: &[u64],
    elem_clean: &mut [u64],
    elem_has_values: &[u64],
    elem_slots: &[Option<ElementsKind>],
    promises: &mut Arena<PromiseData>,
    closures: &mut Arena<ClosureData>,
    generators: &mut Arena<GeneratorData>,
    upvalues: &mut Arena<UpvalueCell>,
    upval_lists: &UpvalSlab,
    work: &mut Work,
    raw: u32,
    all_clean: bool,
    last_proto: &mut u32,
    last_array_proto: &mut u32,
    last_shared_owner: &mut u32,
    has_waiting: &mut bool,
    newly_old: &mut i64,
    visited: &mut usize,
    next: &mut u32,
) -> Option<Pending> {
    let index = raw as usize;
    let Some([first, second]) = cells.get_mut(index..index + 2) else {
        return None;
    };
    let word3 = second[1];
    debug_assert_ne!(((word3 >> 16) & 0xFF) as u8, ObjectKind::Free.as_u8());
    if !all_clean && word3 & u64::from(FLAG_CLEAN) == 0 {
        second[1] = word3 | u64::from(FLAG_CLEAN);
        *newly_old += 1;
    }
    let word0 = first[0];
    let word1 = first[1];
    if *has_waiting && let Some(id) = ObjectId::from_raw(raw) {
        work.wake_slow(Value::from_object(id));
        *has_waiting = work.has_waiting();
    }
    if (word1 as u32) == 0 && (word3 & PLAIN_MASK) == PLAIN_ORDINARY {
        let aux = (word1 >> 32) as u32;
        if aux == 0 || (word0 as u32) != ShapeId::DICT.0 {
            *visited += 1;
            scan_plain_fast(
                cells,
                marks,
                str_clean,
                str_compound,
                work,
                next,
                last_proto,
                index,
                word0,
                word3,
            );
            if aux != 0 {
                scan_overflow_cold(
                    cells,
                    page_class,
                    marks,
                    str_clean,
                    str_compound,
                    work,
                    next,
                    aux,
                );
            }
            return None;
        }
    }
    if (word1 >> 32) == 0 && (word3 & PLAIN_ARRAY_MASK) == PLAIN_ARRAY {
        *visited += 1;
        let proto = (word0 >> 32) as u32;
        mark_proto_words(marks, &mut work.gray, next, last_array_proto, proto);
        if word3 & u64::from(FLAG_SHARED_ELEMENTS) != 0 {
            let owner = second[0] as u32;
            if owner != 0 && owner != *last_shared_owner {
                *last_shared_owner = owner;
                mark_shared_owner_slow(marks, &mut work.gray, owner);
            }
            return None;
        }
        let elements_id = word1 as u32;
        if elements_id != 0
            && let Some(word) = elem_clean.get_mut((elements_id >> 6) as usize)
        {
            let prev = *word;
            let bit = 1u64 << (elements_id & 63);
            if prev & bit == 0 {
                *word = prev | bit;
                if !elem_has_values.is_empty() && bit_contains(elem_has_values, elements_id) {
                    scan_elements_slots(
                        elem_slots,
                        elements_id,
                        marks,
                        str_clean,
                        str_compound,
                        work,
                        next,
                    );
                }
            }
        }
        return None;
    }
    if word1 == 0 && (word3 & PLAIN_MASK) == PLAIN_CLOSURE {
        let payload = second[0];
        *visited += 1;
        if FULL && (word3 & (0xFF << 24)) == 0 && (payload as u32) == 0 {
            mark_proto_words(
                marks,
                &mut work.gray,
                next,
                &mut work.last[3],
                (word0 >> 32) as u32,
            );
            if let Some(raw) = core::num::NonZeroU32::new((payload >> 32) as u32) {
                work.code(crate::value::ChunkId::new(raw));
            }
            return None;
        }
        filtered::scan_closure_fast(
            cells,
            marks,
            str_clean,
            str_compound,
            closures,
            upvalues,
            upval_lists,
            work,
            next,
            index,
            word0,
            word3,
            payload,
        );
        return None;
    }
    if word1 == 0 && (word3 & PLAIN_ARRAY_MASK) == PLAIN_PROMISE {
        let payload = second[0];
        *visited += 1;
        if FULL {
            mark_proto_words(
                marks,
                &mut work.gray,
                next,
                &mut work.last[2],
                (word0 >> 32) as u32,
            );
            let tag = (word3 >> 32) as u32;
            if tag >= PROMISE_INLINE_THEN_FULFILL {
                push_obj_raw(marks, &mut work.gray, next, payload as u32);
                push_obj_raw(marks, &mut work.gray, next, (payload >> 32) as u32);
                return None;
            }
            if tag >= PROMISE_INLINE_ADOPT {
                push_obj_raw(marks, &mut work.gray, next, payload as u32);
                return None;
            }
            if tag == PROMISE_INLINE_PENDING
                || (tag == PROMISE_INLINE_FULFILLED && !Value::from_bits(payload).is_gc_managed())
            {
                return None;
            }
        }
        scan_promise_fast(
            marks,
            str_clean,
            str_compound,
            promises,
            work,
            next,
            word0,
            word3,
            payload,
        );
        return None;
    }
    if word1 == 0 && (word3 & PLAIN_ARRAY_MASK) == PLAIN_GENERATOR {
        *visited += 1;
        filtered::scan_generator_fast(
            marks,
            str_clean,
            str_compound,
            generators,
            work,
            next,
            word0,
            second[0],
        );
        return None;
    }
    ObjectId::from_raw(raw).map(Pending::Scan)
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn drain_fast<const FULL: bool>(
    cells: &mut [[u64; 2]],
    page_class: &[u8],
    marks: &mut [u64],
    str_clean: &mut [u64],
    str_compound: &[u64],
    elem_clean: &mut [u64],
    elem_has_values: &[u64],
    elem_slots: &[Option<ElementsKind>],
    promises: &mut Arena<PromiseData>,
    closures: &mut Arena<ClosureData>,
    generators: &mut Arena<GeneratorData>,
    upvalues: &mut Arena<UpvalueCell>,
    upval_lists: &UpvalSlab,
    work: &mut Work,
) -> (i64, usize, Option<Pending>) {
    let mut newly_old = 0i64;
    let mut visited = 0usize;
    let mut last_proto = work.last[0];
    let mut last_array_proto = work.last[1];
    let mut last_shared_owner = 0u32;
    let mut has_waiting = work.has_waiting();
    let mut batch = [0u32; BATCH_LEN];
    let mut next = 0u32;
    let mut pending = None;
    'drain: loop {
        let mut k = 1;
        let mut all_clean = false;
        if FULL && work.gray.len() >= MIN_BATCH_LEN {
            if next != 0 {
                work.gray.push(next);
                next = 0;
            }
            let len = work.gray.len();
            k = len.min(BATCH_LEN);
            let base = len - k;
            batch[..k].copy_from_slice(&work.gray[base..len]);
            work.gray.truncate(base);
            let (_, and3) = prefetch_batch(cells, &batch[..k], last_proto);
            all_clean = and3 & u64::from(FLAG_CLEAN) != 0;
        } else if next != 0 {
            batch[0] = next;
            next = 0;
        } else if let Some(raw) = work.gray.pop() {
            batch[0] = raw;
        } else if let Some(value) = work.values.pop() {
            match pop_value_to_mark(cells, marks, str_clean, str_compound, value) {
                PopOutcome::Object(raw) => batch[0] = raw,
                PopOutcome::Continue => continue,
                PopOutcome::Pending(item) => {
                    pending = Some(item);
                    break 'drain;
                }
            }
        } else {
            break;
        }
        for i in 0..k {
            let outcome = scan_marked_object::<FULL>(
                cells,
                page_class,
                marks,
                str_clean,
                str_compound,
                elem_clean,
                elem_has_values,
                elem_slots,
                promises,
                closures,
                generators,
                upvalues,
                upval_lists,
                work,
                batch[i],
                all_clean,
                &mut last_proto,
                &mut last_array_proto,
                &mut last_shared_owner,
                &mut has_waiting,
                &mut newly_old,
                &mut visited,
                &mut next,
            );
            if FULL && k > 1 && next != 0 {
                work.gray.push(next);
                next = 0;
            }
            if let Some(item) = outcome {
                if next != 0 {
                    work.gray.push(next);
                    next = 0;
                }
                if k > 1 {
                    work.gray.extend_from_slice(&batch[i + 1..k]);
                }
                pending = Some(item);
                break 'drain;
            }
        }
    }
    work.last[0] = last_proto;
    work.last[1] = last_array_proto;
    if next != 0 {
        work.gray.push(next);
    }
    (newly_old, visited, pending)
}

#[cfg(target_arch = "x86_64")]
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn drain_fast_full_x86(
    cells: &mut [[u64; 2]],
    page_class: &[u8],
    marks: &mut [u64],
    str_clean: &mut [u64],
    str_compound: &[u64],
    elem_clean: &mut [u64],
    elem_has_values: &[u64],
    elem_slots: &[Option<ElementsKind>],
    promises: &mut Arena<PromiseData>,
    closures: &mut Arena<ClosureData>,
    generators: &mut Arena<GeneratorData>,
    upvalues: &mut Arena<UpvalueCell>,
    upval_lists: &UpvalSlab,
    work: &mut Work,
) -> (i64, usize, Option<Pending>) {
    let mut newly_old = 0i64;
    let mut visited = 0usize;
    let mut last_proto = work.last[0];
    let mut last_array_proto = work.last[1];
    let mut last_shared_owner = 0u32;
    let mut has_waiting = work.has_waiting();
    let mut ring = [0u32; PREFETCH_RING_LEN];
    let mut head = 0usize;
    let mut tail = 0usize;
    let mut next = 0u32;
    let mut pending = None;
    'drain: loop {
        if next != 0 {
            if tail.wrapping_sub(head) < PREFETCH_RING_LEN {
                prefetch_object(cells, next);
                ring[tail & PREFETCH_RING_MASK] = next;
                tail = tail.wrapping_add(1);
            } else {
                work.gray.push(next);
            }
            next = 0;
        }
        while tail.wrapping_sub(head) < PREFETCH_RING_LEN {
            let Some(raw) = work.gray.pop() else {
                break;
            };
            prefetch_object(cells, raw);
            ring[tail & PREFETCH_RING_MASK] = raw;
            tail = tail.wrapping_add(1);
        }
        let raw = if head != tail {
            let raw = ring[head & PREFETCH_RING_MASK];
            head = head.wrapping_add(1);
            raw
        } else if let Some(value) = work.values.pop() {
            match pop_value_to_mark(cells, marks, str_clean, str_compound, value) {
                PopOutcome::Object(raw) => raw,
                PopOutcome::Continue => continue,
                PopOutcome::Pending(item) => {
                    pending = Some(item);
                    break 'drain;
                }
            }
        } else {
            break;
        };
        let outcome = scan_marked_object::<true>(
            cells,
            page_class,
            marks,
            str_clean,
            str_compound,
            elem_clean,
            elem_has_values,
            elem_slots,
            promises,
            closures,
            generators,
            upvalues,
            upval_lists,
            work,
            raw,
            false,
            &mut last_proto,
            &mut last_array_proto,
            &mut last_shared_owner,
            &mut has_waiting,
            &mut newly_old,
            &mut visited,
            &mut next,
        );
        if let Some(item) = outcome {
            if next != 0 {
                work.gray.push(next);
                next = 0;
            }
            while head != tail {
                work.gray.push(ring[head & PREFETCH_RING_MASK]);
                head = head.wrapping_add(1);
            }
            pending = Some(item);
            break 'drain;
        }
    }
    work.last[0] = last_proto;
    work.last[1] = last_array_proto;
    debug_assert_eq!(head, tail);
    debug_assert_eq!(next, 0);
    (newly_old, visited, pending)
}

#[inline(never)]
fn mark_string_fast(strings: &mut StringArena, work: &mut Work, mut id: StringId) {
    while let Some(text) = strings.settle(id) {
        let [first, second] = text.children();
        let Some(first) = first else {
            return;
        };
        if let Some(second) = second
            && !strings.mark_flat_if_simple(second)
        {
            work.values.push(Value::from_string(second));
        }
        if strings.mark_flat_if_simple(first) {
            return;
        }
        id = first;
    }
}

fn scan(heap: &mut Heap, work: &mut Work, id: ObjectId, header: &mut ObjHeader) {
    work.visited += 1;
    // Nearly all objects share a few prototypes, so this one has most likely been seen. Queueing
    // it for each of them would double the work for small objects.
    if let Some(proto) = header.proto
        && heap.marks.contains(proto.raw())
    {
        header.proto = None;
    }
    {
        let mut edges = FilteredEdges::new(heap.marks.words(), &heap.strings, work);
        heap.trace_cell(id, header, &mut edges);
    }
    if heap.settle_slots(id, header, work) {
        work.note_weak(id, header);
    }
}

#[cfg(test)]
#[path = "mark_tests.rs"]
mod tests;
