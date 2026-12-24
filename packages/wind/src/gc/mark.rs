// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Finds what is alive. A young collection takes every old value for alive and only reads the
//! old ones that were written to, because no others can refer to a young value.

use core::cell::RefCell;

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::heap::{
    Arena, CELL_ELEM_SHIFT, CELL_ELEM_VALUES, Edges, ElementsArena, ElementsKind, FLAG_CLEAN,
    FLAG_EXOTIC, FLAG_SHARED_ELEMENTS, FLAG_TRACE, Heap, ObjHeader, ObjectKind, PromiseData, Trace,
    payload_index,
};
use crate::heap::promise::PROMISE_INLINE_FULFILLED;
use crate::string::StringArena;
use crate::value::{ChunkId, ObjectId, StringId, SymbolId, UpvalId, Value};

use super::code::ReachedCode;

const PLAIN_MASK: u64 = (0xFF << 16) | (FLAG_EXOTIC as u64) | (FLAG_TRACE as u64);
const PLAIN_ORDINARY: u64 = (ObjectKind::Ordinary as u64) << 16;
const PLAIN_ARRAY_MASK: u64 = (0xFF << 16)
    | (0xFF << 24)
    | (FLAG_EXOTIC as u64)
    | (FLAG_SHARED_ELEMENTS as u64)
    | (FLAG_TRACE as u64);
const PLAIN_ARRAY: u64 = (ObjectKind::Array as u64) << 16;
const PLAIN_PROMISE_MASK: u64 =
    (0xFF << 16) | (0xFF << 24) | (FLAG_EXOTIC as u64) | (FLAG_TRACE as u64);
const PLAIN_PROMISE: u64 = (ObjectKind::Promise as u64) << 16;

/// What a collection still has to look at, and the weak collections it came across. Those are
/// dealt with at the end, when it is known what has died.
pub(crate) struct Work {
    values: Vec<Value>,
    upvalues: Vec<UpvalId>,
    pub(super) visited: usize,
    pub(crate) full: bool,
    /// Set while a full collection also finds out which code is alive.
    /// Otherwise all of it is, and its constants are among the roots.
    pub(super) code: Option<ReachedCode>,
    pub(super) waiting: Option<FxHashMap<Value, SmallVec<[Value; 1]>>>,
    /// How many of `weak_maps` have been read. Marking comes back to them after it has read some
    /// code, and there can be more of them then.
    pub(super) maps_read: usize,
    last_proto: u32,
    last_array_proto: u32,
    last_promise_proto: u32,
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
            upvalues: Vec::new(),
            visited: 0,
            full: false,
            code: None,
            waiting: None,
            maps_read: 0,
            last_proto: 0,
            last_array_proto: 0,
            last_promise_proto: 0,
            weak_maps: Vec::new(),
            weak_sets: Vec::new(),
            weak_refs: Vec::new(),
            registries: Vec::new(),
        }
    }

    /// Empties the lists for the next collection, keeping their room.
    pub(super) fn clear(&mut self) {
        self.values.clear();
        self.upvalues.clear();
        self.visited = 0;
        self.full = false;
        self.code = None;
        if let Some(waiting) = &mut self.waiting {
            waiting.clear();
        }
        self.maps_read = 0;
        self.last_proto = 0;
        self.last_array_proto = 0;
        self.last_promise_proto = 0;
        self.weak_maps.clear();
        self.weak_sets.clear();
        self.weak_refs.clear();
        self.registries.clear();
    }

    /// Empties the lists and drops any buffer that a very large collection grew.
    pub(crate) fn cap_retained(&mut self) {
        self.clear();
        cap_list(&mut self.values);
        cap_list(&mut self.upvalues);
        cap_list(&mut self.weak_maps);
        cap_list(&mut self.weak_sets);
        cap_list(&mut self.weak_refs);
        cap_list(&mut self.registries);
        if self.waiting.as_ref().is_some_and(|w| w.capacity() > 4096) {
            self.waiting = None;
        }
    }

    /// Gives back the room that a very large collection needed.
    pub(crate) fn trim(&mut self) {
        crate::heap::trim_list(&mut self.values);
        crate::heap::trim_list(&mut self.upvalues);
        crate::heap::trim_list(&mut self.weak_maps);
        crate::heap::trim_list(&mut self.weak_sets);
        crate::heap::trim_list(&mut self.weak_refs);
        crate::heap::trim_list(&mut self.registries);
        if let Some(waiting) = &mut self.waiting {
            crate::heap::trim_map(waiting);
        }
    }

    #[inline(always)]
    fn wake(&mut self, key: Value) {
        if self.waiting.as_ref().is_some_and(|w| !w.is_empty()) {
            self.wake_slow(key);
        }
    }

    #[cold]
    #[inline(never)]
    fn wake_slow(&mut self, key: Value) {
        if let Some(waiting) = &mut self.waiting {
            for value in waiting.remove(&waiting_key(key)).into_iter().flatten() {
                self.value(value);
            }
        }
    }

    fn push_root(&mut self, value: Value) {
        self.value(value);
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

// Skips already-marked objects and settled strings so scanning dirty old slots
// does not bloat `Work::values` with old references during young collections.
pub(crate) struct FilteredEdges<'a> {
    marks: &'a [u64],
    strings: &'a StringArena,
    work: &'a mut Work,
}

impl<'a> FilteredEdges<'a> {
    #[inline(always)]
    pub(crate) fn new(marks: &'a [u64], strings: &'a StringArena, work: &'a mut Work) -> Self {
        Self {
            marks,
            strings,
            work,
        }
    }
}

impl Edges for FilteredEdges<'_> {
    #[inline(always)]
    fn value(&mut self, value: Value) {
        push_slot_words(self.marks, self.strings, self.work, value);
    }

    #[inline(always)]
    fn upvalue(&mut self, id: UpvalId) {
        self.work.upvalue(id);
    }

    #[inline]
    fn weak(&mut self, target: Value) {
        if !self.work.full {
            self.value(target);
        }
    }

    #[inline(always)]
    fn code(&mut self, id: ChunkId) {
        self.work.code(id);
    }

    fn code_name(&mut self, id: ChunkId) {
        self.work.code_name(id);
    }
}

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
            work.push_root(value);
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
        if cells.get_raw(raw).is_some_and(|cell| cell.open)
            && let Some(id) = UpvalId::from_raw(raw)
        {
            work.upvalue(id);
        }
    }
}

// Keeps the active work list at a constant static address below Wasm minimum memory so
// TurboFan omits bounds checks on work-stack header traffic during marking.
thread_local! {
    static MARK_WORK: RefCell<Work> = const { RefCell::new(Work::new()) };
}

// Swaps the caller's work list back out of `MARK_WORK` on unwind so panics never leave
// retained buffers stranded in the thread-local slot.
struct RestoreWork<'a> {
    slot: &'a mut Work,
    caller: &'a mut Work,
}

impl Drop for RestoreWork<'_> {
    fn drop(&mut self) {
        core::mem::swap(self.slot, self.caller);
    }
}

enum Pending {
    Scan(ObjectId),
    Other(Value),
}

#[inline(never)]
pub(super) fn drain(heap: &mut Heap, work: &mut Work) {
    MARK_WORK.with(|slot| {
        let mut guard = slot.borrow_mut();
        core::mem::swap(&mut *guard, work);
        let restore = RestoreWork {
            slot: &mut guard,
            caller: work,
        };
        drain_in(heap, restore.slot);
    });
}

#[inline(always)]
fn drain_in(heap: &mut Heap, work: &mut Work) {
    if work.values.capacity() == 0 {
        work.values.reserve(256);
    }
    loop {
        let (newly_old, visited, pending) = {
            let Heap {
                cells,
                marks,
                strings,
                elements,
                promises,
                ..
            } = heap;
            drain_fast(
                cells.as_mut_slice(),
                marks.words_mut(),
                strings,
                elements,
                promises,
                work,
            )
        };
        heap.became_old += newly_old;
        work.visited += visited;
        if let Some(pending) = pending {
            match pending {
                Pending::Scan(id) => {
                    let mut header = heap.read_header_raw(id.raw());
                    scan(heap, work, id, &mut header);
                }
                Pending::Other(value) => mark_other(heap, work, value),
            }
            continue;
        }
        let Some(id) = work.upvalues.pop() else {
            return;
        };
        if let Some(cell) = heap.upvalues.settle(id.raw()) {
            cell.trace(work);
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
fn drain_fast(
    cells: &mut [[u64; 2]],
    marks: &mut [u64],
    strings: &mut StringArena,
    elements: &mut ElementsArena,
    promises: &mut Arena<PromiseData>,
    work: &mut Work,
) -> (i64, usize, Option<Pending>) {
    let mut newly_old = 0i64;
    let mut visited = 0usize;
    while let Some(value) = work.values.pop() {
        if let Some(id) = value.as_object() {
            let pending = mark_object_fast(
                cells,
                marks,
                strings,
                elements,
                promises,
                work,
                id,
                value,
                &mut newly_old,
                &mut visited,
            );
            if let Some(pending) = pending {
                return (newly_old, visited, Some(pending));
            }
        } else if let Some(id) = value.as_string() {
            mark_string_fast(strings, work, id);
        } else {
            return (newly_old, visited, Some(Pending::Other(value)));
        }
    }
    (newly_old, visited, None)
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn mark_object_fast(
    cells: &mut [[u64; 2]],
    marks: &mut [u64],
    strings: &StringArena,
    elements: &mut ElementsArena,
    promises: &mut Arena<PromiseData>,
    work: &mut Work,
    id: ObjectId,
    value: Value,
    newly_old: &mut i64,
    visited: &mut usize,
) -> Option<Pending> {
    let raw = id.raw();
    let mark_word = marks.get_mut((raw >> 6) as usize)?;
    let prev = *mark_word;
    let bit = 1u64 << (raw & 63);
    if prev & bit != 0 {
        return None;
    }
    let index = raw as usize;
    let Some([first, second]) = cells.get_mut(index..index + 2) else {
        return None;
    };
    let word3 = second[1];
    if ((word3 >> 16) & 0xFF) as u8 == ObjectKind::Free.as_u8() {
        return None;
    }
    *mark_word = prev | bit;
    if word3 & u64::from(FLAG_CLEAN) == 0 {
        second[1] = word3 | u64::from(FLAG_CLEAN);
        *newly_old += 1;
    }
    let word0 = first[0];
    let word1 = first[1];
    let payload = second[0];
    work.wake(value);
    if word1 == 0 && (word3 & PLAIN_MASK) == PLAIN_ORDINARY {
        *visited += 1;
        scan_plain_fast(cells, marks, strings, work, index, word0, word3);
        return None;
    }
    if (word1 >> 32) == 0 && (word3 & PLAIN_ARRAY_MASK) == PLAIN_ARRAY {
        *visited += 1;
        scan_array_fast(
            cells,
            marks,
            strings,
            elements,
            work,
            word0,
            word1 as u32,
            word3,
            payload,
        );
        return None;
    }
    if word1 == 0 && (word3 & PLAIN_PROMISE_MASK) == PLAIN_PROMISE {
        *visited += 1;
        scan_promise_fast(marks, strings, promises, work, word0, word3, payload);
        return None;
    }
    Some(Pending::Scan(id))
}

#[inline(always)]
fn bit_contains(words: &[u64], index: u32) -> bool {
    words
        .get((index >> 6) as usize)
        .is_some_and(|&word| (word >> (index & 63)) & 1 != 0)
}

#[inline(always)]
fn mark_proto_words(marks: &[u64], values: &mut Vec<Value>, cached: &mut u32, proto: u32) {
    if proto == 0 || proto == *cached {
        return;
    }
    if bit_contains(marks, proto) {
        *cached = proto;
    } else if let Some(proto_id) = ObjectId::from_raw(proto) {
        values.push(Value::from_object(proto_id));
    }
}

#[inline(always)]
fn scan_plain_fast(
    cells: &[[u64; 2]],
    marks: &[u64],
    strings: &StringArena,
    work: &mut Work,
    index: usize,
    word0: u64,
    word3: u64,
) {
    mark_proto_words(
        marks,
        &mut work.values,
        &mut work.last_proto,
        (word0 >> 32) as u32,
    );
    let first_slot = index + 2;
    let end_slot = first_slot + (((word3 >> 24) & 0xFF) as usize) / 2;
    let slots = cells.get(first_slot..end_slot).unwrap_or(&[]);
    for &bits in slots.as_flattened() {
        push_slot_words(marks, strings, work, Value(bits));
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn scan_array_fast(
    cells: &[[u64; 2]],
    marks: &[u64],
    strings: &StringArena,
    elements: &mut ElementsArena,
    work: &mut Work,
    word0: u64,
    elements_id: u32,
    word3: u64,
    payload: u64,
) {
    mark_proto_words(
        marks,
        &mut work.values,
        &mut work.last_array_proto,
        (word0 >> 32) as u32,
    );
    let cell_tag = ((word3 as u16) >> CELL_ELEM_SHIFT) & 3;
    if cell_tag != 0 {
        if cell_tag == u16::from(CELL_ELEM_VALUES) {
            let start = payload as u32 as usize;
            let len = (payload >> 32) as usize;
            for &bits in cells.as_flattened().get(start..start + len).unwrap_or(&[]) {
                push_slot_words(marks, strings, work, Value(bits));
            }
        }
        return;
    }
    if elements_id == 0 {
        return;
    }
    match elements.settle_raw(elements_id) {
        Some(ElementsKind::PackedValues(values)) => {
            for &value in values {
                push_slot_words(marks, strings, work, value);
            }
        }
        Some(ElementsKind::InlineValue(value)) => {
            push_slot_words(marks, strings, work, *value);
        }
        Some(ElementsKind::Sparse(map)) => {
            for &value in map.values() {
                push_slot_words(marks, strings, work, value);
            }
        }
        _ => {}
    }
}

#[inline(always)]
fn scan_promise_fast(
    marks: &[u64],
    strings: &StringArena,
    promises: &mut Arena<PromiseData>,
    work: &mut Work,
    word0: u64,
    word3: u64,
    payload: u64,
) {
    mark_proto_words(
        marks,
        &mut work.values,
        &mut work.last_promise_proto,
        (word0 >> 32) as u32,
    );
    if (word3 >> 32) as u32 == PROMISE_INLINE_FULFILLED {
        push_slot_words(marks, strings, work, Value::from_bits(payload));
    } else if let Some(promise) = promises.settle(payload as u32) {
        promise.trace(work);
    }
}

#[inline(always)]
fn push_slot_words(marks: &[u64], strings: &StringArena, work: &mut Work, value: Value) {
    if !value.is_gc_managed() {
        return;
    }
    if let Some(id) = value.as_object() {
        if bit_contains(marks, id.raw()) {
            return;
        }
    } else if let Some(id) = value.as_string()
        && strings.is_settled(id)
    {
        return;
    }
    work.values.push(value);
}

#[inline(always)]
fn mark_string_fast(strings: &mut StringArena, work: &mut Work, mut id: StringId) {
    while let Some(text) = strings.settle(id) {
        let [first, second] = text.children();
        let Some(first) = first else {
            return;
        };
        if let Some(second) = second
            && !strings.is_settled(second)
        {
            work.values.push(Value::from_string(second));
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
mod tests {
    use super::*;
    use crate::gc::{RootScope, collect, collect_young};
    use crate::heap::{Phase, PromiseData, SlabClass, WeakMapData};
    use crate::host::NoopHostHooks;

    #[test]
    fn drain_marks_fast_paths_wakes_lazy_weak_entries_and_restores_static_slot() {
        let mut heap = Heap::new();
        let mut hooks = NoopHostHooks;
        let (holder, key1, key2, weak_val, array, promise, text) = {
            let mut scope = RootScope::new(&mut heap);
            let key1 = scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
            scope.root_obj(key1);
            let key2 = scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
            scope.root_obj(key2);
            let weak_val = scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
            scope.root_obj(weak_val);

            let map1 = scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::WeakMap));
            scope.root_obj(map1);
            let map1_raw = scope.heap_mut().weak_maps.alloc_raw(WeakMapData {
                entries: [(Value::from_object(key1), Value::from_object(key2))]
                    .into_iter()
                    .collect(),
                ..WeakMapData::default()
            });
            scope.heap_mut().set_payload(map1, u64::from(map1_raw));

            let map2 = scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::WeakMap));
            scope.root_obj(map2);
            let map2_raw = scope.heap_mut().weak_maps.alloc_raw(WeakMapData {
                entries: [(Value::from_object(key2), Value::from_object(weak_val))]
                    .into_iter()
                    .collect(),
                ..WeakMapData::default()
            });
            scope.heap_mut().set_payload(map2, u64::from(map2_raw));

            let text = scope.heap_mut().alloc_latin1(b"mark-fast-path");
            scope.root_val(Value::from_string(text));
            let array = scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Array));
            scope.root_obj(array);
            let elems = scope
                .heap_mut()
                .alloc_elements(ElementsKind::PackedValues(vec![Value::from_string(text)]));
            let mut arr_header = scope.heap().header(array);
            arr_header.elements = Some(elems);
            scope.heap_mut().set_header(array, &arr_header);

            let promise = scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Promise));
            scope.root_obj(promise);
            let prom_raw = scope.heap_mut().promises.alloc_raw(PromiseData {
                phase: Phase::Fulfilled(Value::from_object(key1)),
                ..PromiseData::default()
            });
            scope.heap_mut().set_payload(promise, u64::from(prom_raw));

            let holder = scope
                .heap_mut()
                .alloc_object(SlabClass::Class2, ObjHeader::new(ObjectKind::Ordinary));
            scope.root_obj(holder);
            assert!(
                scope
                    .heap_mut()
                    .set_inline(holder, 0, Value::from_object(map1))
            );
            assert!(
                scope
                    .heap_mut()
                    .set_inline(holder, 1, Value::from_object(map2))
            );
            assert!(
                scope
                    .heap_mut()
                    .set_inline(holder, 2, Value::from_object(array))
            );
            assert!(
                scope
                    .heap_mut()
                    .set_inline(holder, 3, Value::from_object(promise))
            );
            (holder, key1, key2, weak_val, array, promise, text)
        };
        let stats = collect(&mut heap, &[Value::from_object(holder)], &mut hooks);
        assert_eq!(stats.objects_freed, 0);
        assert_eq!(stats.objects_visited, 8);
        assert!(heap.is_live(key1) && heap.is_live(key2) && heap.is_live(weak_val));
        assert!(heap.is_live(array) && heap.is_live(promise));
        assert!(heap.strings.get(text).is_some());
        assert_eq!(heap.miscounted(), []);
        MARK_WORK.with(|slot| {
            let work = slot.borrow();
            assert!(work.values.is_empty() && work.values.capacity() == 0);
            assert!(work.waiting.is_none());
        });
    }

    #[test]
    fn filtered_edges_skip_settled_old_refs_and_keep_young_refs() {
        let mut heap = Heap::new();
        let mut hooks = NoopHostHooks;
        let (old_target, old_text, holder, elems, other) = {
            let mut scope = RootScope::new(&mut heap);
            let old_target = scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
            scope.root_obj(old_target);
            let old_text = scope.heap_mut().alloc_latin1(b"old-text");
            scope.root_val(Value::from_string(old_text));
            let holder = scope
                .heap_mut()
                .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Array));
            scope.root_obj(holder);
            let elems = scope
                .heap_mut()
                .alloc_elements(ElementsKind::PackedValues(Vec::new()));
            let mut arr_header = scope.heap().header(holder);
            arr_header.elements = Some(elems);
            scope.heap_mut().set_header(holder, &arr_header);
            let other = scope
                .heap_mut()
                .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary));
            scope.root_obj(other);
            (old_target, old_text, holder, elems, other)
        };
        collect(
            &mut heap,
            &[
                Value::from_object(old_target),
                Value::from_string(old_text),
                Value::from_object(holder),
                Value::from_object(other),
            ],
            &mut hooks,
        );
        let (young_obj, young_text, young_sym) = {
            let mut scope = RootScope::new(&mut heap);
            scope.root_obj(old_target);
            scope.root_val(Value::from_string(old_text));
            scope.root_obj(holder);
            scope.root_obj(other);
            let young_obj = scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
            let young_text = scope.heap_mut().alloc_latin1(b"young-text");
            let young_sym = scope.heap_mut().alloc_symbol(Some(young_text), false);
            (young_obj, young_text, young_sym)
        };
        assert!(heap.set_inline(holder, 0, Value::from_object(old_target)));
        assert!(heap.set_inline(holder, 1, Value::from_string(old_text)));
        assert!(heap.set_inline(other, 0, Value::from_object(young_obj)));
        assert!(heap.set_inline(other, 1, Value::from_symbol(young_sym)));
        if let Some(mut slot) = heap.elements.get_mut(elems)
            && let ElementsKind::PackedValues(values) = &mut *slot
        {
            values.resize(500, Value::from_object(old_target));
            values.resize(1000, Value::from_string(old_text));
            values.push(Value::from_string(young_text));
        }
        let mut work = Work::new();
        add_roots(&mut heap, &mut work, &[]);
        assert_eq!(work.values.len(), 3);
        assert!(work.values.capacity() < 64);
        drain(&mut heap, &mut work);
        assert!(heap.is_settled(Value::from_object(young_obj)));
        assert!(heap.is_settled(Value::from_string(young_text)));
        assert!(heap.is_settled(Value::from_symbol(young_sym)));
    }

    #[test]
    fn add_roots_drains_at_threshold_to_bound_mark_stack() {
        let mut heap = Heap::new();
        let mut hooks = NoopHostHooks;
        let (arr1, elems1, arr2) = {
            let mut scope = RootScope::new(&mut heap);
            let arr1 = scope
                .heap_mut()
                .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Array));
            scope.root_obj(arr1);
            let elems1 = scope
                .heap_mut()
                .alloc_elements(ElementsKind::PackedValues(Vec::new()));
            let mut arr_header = scope.heap().header(arr1);
            arr_header.elements = Some(elems1);
            scope.heap_mut().set_header(arr1, &arr_header);
            let arr2 = scope
                .heap_mut()
                .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary));
            scope.root_obj(arr2);
            (arr1, elems1, arr2)
        };
        collect(
            &mut heap,
            &[Value::from_object(arr1), Value::from_object(arr2)],
            &mut hooks,
        );
        let young_obj = {
            let mut scope = RootScope::new(&mut heap);
            scope.root_obj(arr1);
            scope.root_obj(arr2);
            scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary))
        };
        if let Some(mut slot) = heap.elements.get_mut(elems1)
            && let ElementsKind::PackedValues(values) = &mut *slot
        {
            values.resize(4500, Value::from_object(young_obj));
        }
        assert!(heap.set_inline(arr1, 0, Value::from_object(young_obj)));
        assert!(heap.set_inline(arr2, 0, Value::from_object(young_obj)));
        let mut work = Work::new();
        add_roots(&mut heap, &mut work, &[]);
        assert!(work.values.is_empty());
        assert!(heap.is_settled(Value::from_object(young_obj)));
    }

    #[test]
    fn young_collection_keeps_filtered_refs_and_wakes_weak_map() {
        let mut heap = Heap::new();
        let mut hooks = NoopHostHooks;
        let (holder, elems, map, map_raw) = {
            let mut scope = RootScope::new(&mut heap);
            let holder = scope
                .heap_mut()
                .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Array));
            scope.root_obj(holder);
            let elems = scope
                .heap_mut()
                .alloc_elements(ElementsKind::PackedValues(Vec::new()));
            let mut arr_header = scope.heap().header(holder);
            arr_header.elements = Some(elems);
            scope.heap_mut().set_header(holder, &arr_header);
            let map = scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::WeakMap));
            scope.root_obj(map);
            let map_raw = scope.heap_mut().weak_maps.alloc_raw(WeakMapData::default());
            scope.heap_mut().set_payload(map, u64::from(map_raw));
            (holder, elems, map, map_raw)
        };
        collect(
            &mut heap,
            &[Value::from_object(holder), Value::from_object(map)],
            &mut hooks,
        );
        let (young_key, young_val) = {
            let mut scope = RootScope::new(&mut heap);
            scope.root_obj(holder);
            scope.root_obj(map);
            let young_val = scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
            scope.root_obj(young_val);
            let young_key = scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
            (young_key, young_val)
        };
        if let Some(mut slot) = heap.elements.get_mut(elems)
            && let ElementsKind::PackedValues(values) = &mut *slot
        {
            values.push(Value::from_object(young_key));
        }
        if let Some(mut map_data) = heap.weak_maps.get_raw_mut(map_raw) {
            map_data
                .entries
                .insert(Value::from_object(young_key), Value::from_object(young_val));
        }
        collect_young(
            &mut heap,
            &[Value::from_object(holder), Value::from_object(map)],
            &mut hooks,
        );
        assert!(heap.is_live(young_key));
        assert!(heap.is_live(young_val));
        assert_eq!(heap.miscounted(), []);
    }
}
