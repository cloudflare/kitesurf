// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Finds what is alive. A young collection takes every old value for alive and only reads the
//! old ones that were written to, because no others can refer to a young value.

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::heap::bits::BitSet;
use crate::heap::{
    Edges, ElementsKind, FLAG_CLEAN, FLAG_EXOTIC, FLAG_TRACE, Heap, ObjHeader, ObjectKind, Trace,
    payload_index,
};
use crate::string::StringArena;
use crate::value::{ChunkId, ObjectId, StringId, SymbolId, UpvalId, Value};

use super::code::ReachedCode;

const PLAIN_MASK: u64 = (0xFF << 16) | (FLAG_EXOTIC as u64) | (FLAG_TRACE as u64);
const PLAIN_ORDINARY: u64 = (ObjectKind::Ordinary as u64) << 16;
const PLAIN_ARRAY_MASK: u64 =
    (0xFF << 16) | (0xFF << 24) | (FLAG_EXOTIC as u64) | (FLAG_TRACE as u64);
const PLAIN_ARRAY: u64 = (ObjectKind::Array as u64) << 16;

// Controls how an incremental marking step updates marks and remembered write sets.
// `Afresh` starts a new cycle; `WithWritten` absorbs writes from the mutator on each step.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Begin {
    Afresh,
    WithWritten,
}

/// What a collection still has to look at, and the weak collections it came across. Those are
/// dealt with at the end, when it is known what has died.
#[derive(Clone, Default)]
pub(crate) struct Work {
    pub(crate) full: bool,
    pub(crate) weak_maps: Vec<u32>,
    pub(crate) weak_sets: Vec<u32>,
    pub(crate) weak_refs: Vec<u32>,
    pub(super) registries: Vec<ObjectId>,
    pub(super) waiting: FxHashMap<Value, SmallVec<[Value; 1]>>,
    /// How many of `weak_maps` have been read. Marking comes back to them after it has read some
    /// code, and there can be more of them then.
    pub(super) maps_read: usize,
    /// Set while a full collection also finds out which code is alive.
    /// Otherwise all of it is, and its constants are among the roots.
    pub(super) code: Option<ReachedCode>,
    pub(super) visited: usize,
    last_proto: u32,
    last_array_proto: u32,
    pub(super) values: Vec<Value>,
    pub(super) upvalues: Vec<UpvalId>,
    pub(super) followed: usize,
    pub(super) again: Vec<ObjectId>,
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

/// An object like `document.all` has a second value. Either one can reach it after a weak map
/// has been read, so the entry waits for the usual one.
pub(super) fn waiting_key(key: Value) -> Value {
    key.as_object().map_or(key, Value::from_object)
}

impl Work {
    pub(super) fn new(full: bool) -> Self {
        Self {
            full,
            ..Self::default()
        }
    }

    pub(super) fn remaining(&self) -> usize {
        self.values.len() + self.upvalues.len() + self.again.len()
    }

    #[inline(always)]
    fn wake(&mut self, key: Value) {
        if !self.waiting.is_empty() {
            self.wake_slow(key);
        }
    }

    #[cold]
    #[inline(never)]
    fn wake_slow(&mut self, key: Value) {
        for value in self.waiting.remove(&waiting_key(key)).into_iter().flatten() {
            self.value(value);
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

pub(super) fn add_roots(heap: &mut Heap, work: &mut Work, extra_roots: &[Value]) {
    for id in heap.begin_collection(work) {
        heap.mark_clean(id);
        let header = heap.header(id);
        scan(heap, work, id, &header);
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
        if cells.get_raw(raw).is_some_and(|cell| cell.open)
            && let Some(id) = UpvalId::from_raw(raw)
        {
            work.upvalue(id);
        }
    }
}

pub(super) fn drain(heap: &mut Heap, work: &mut Work) {
    loop {
        while let Some(value) = work.values.pop() {
            mark(heap, work, value);
        }
        let Some(id) = work.upvalues.pop() else {
            return;
        };
        if let Some(cell) = heap.upvalues.settle(id.raw()) {
            cell.trace(work);
        }
    }
}

pub(super) fn add_step_roots(
    heap: &mut Heap,
    work: &mut Work,
    begin: Begin,
    extra_roots: &[Value],
) {
    let written = heap.begin_step_collection(work, begin);
    work.again.extend(written);
    for roots in [heap.roots.values(), extra_roots, &heap.keep_during_job] {
        for &value in roots {
            work.value(value);
        }
    }
}

// Marks open upvalues and pinned or shape-named symbols at the end of incremental marking.
// Deferring this full-arena scan avoids repeating it across intermediate steps.
pub(super) fn hold_shared(heap: &Heap, work: &mut Work) {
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

// Follows references until `work.followed` reaches `end`, returning whether work is empty.
// Kept separate from `drain` so young collections pay no per-pop step counter overhead.
pub(super) fn drain_some(heap: &mut Heap, work: &mut Work, end: usize) -> bool {
    while work.followed < end {
        if let Some(value) = work.values.pop() {
            mark(heap, work, value);
        } else if let Some(id) = work.upvalues.pop() {
            if let Some(cell) = heap.upvalues.settle(id.raw()) {
                cell.trace(work);
            }
        } else if let Some(id) = work.again.pop() {
            read_again(heap, work, id);
        } else {
            return true;
        }
        work.followed += 1;
    }
    false
}

fn read_again(heap: &mut Heap, work: &mut Work, id: ObjectId) {
    let raw = id.raw();
    let is_clean = heap.get_word(raw, 3) & u64::from(FLAG_CLEAN) != 0;
    if is_clean || !heap.marks.contains(raw) {
        return;
    }
    heap.mark_clean(id);
    let index = raw as usize;
    if let Some([first, second]) = heap.cells.get(index..index + 2) {
        let (word0, word1, word3) = (first[0], first[1], second[1]);
        if word1 == 0 && (word3 & PLAIN_MASK) == PLAIN_ORDINARY {
            scan_plain(heap, work, index, word0, word3);
            return;
        }
    }
    let header = heap.header(id);
    scan(heap, work, id, &header);
}

#[inline(always)]
fn mark(heap: &mut Heap, work: &mut Work, value: Value) {
    if let Some(id) = value.as_object() {
        mark_object(heap, work, id, value);
    } else if let Some(id) = value.as_string() {
        mark_string(heap, work, id);
    } else if let Some(id) = value.as_bigint() {
        heap.bigints.settle(id.raw());
    } else if let Some(raw) = value.as_symbol().and_then(Heap::symbol_slot)
        && let Some(symbol) = heap.symbols.settle(raw)
    {
        symbol.trace(work);
        work.wake(value);
    }
}

#[inline(always)]
fn mark_object(heap: &mut Heap, work: &mut Work, id: ObjectId, value: Value) {
    let raw = id.raw();
    if heap.marks.contains(raw) {
        return;
    }
    let index = raw as usize;
    let Some([first, second]) = heap.cells.get_mut(index..index + 2) else {
        return;
    };
    let (word0, word1, word3) = (first[0], first[1], second[1]);
    if ((word3 >> 16) & 0xFF) as u8 == ObjectKind::Free.as_u8() || !heap.marks.insert(raw) {
        return;
    }
    if word3 & u64::from(FLAG_CLEAN) == 0 {
        second[1] = word3 | u64::from(FLAG_CLEAN);
        heap.became_old += 1;
    }
    work.wake(value);
    if word1 == 0 && (word3 & PLAIN_MASK) == PLAIN_ORDINARY {
        scan_plain(heap, work, index, word0, word3);
        return;
    }
    if (word1 >> 32) == 0 && (word3 & PLAIN_ARRAY_MASK) == PLAIN_ARRAY {
        scan_array(heap, work, word0, word1 as u32);
        return;
    }
    let header = heap.read_header_raw(raw);
    scan(heap, work, id, &header);
}

#[inline(always)]
fn mark_proto(marks: &BitSet, values: &mut Vec<Value>, cached: &mut u32, proto: u32) {
    if proto == 0 || proto == *cached {
        return;
    }
    if marks.contains(proto) {
        *cached = proto;
    } else if let Some(proto_id) = ObjectId::from_raw(proto) {
        values.push(Value::from_object(proto_id));
    }
}

#[inline(always)]
fn scan_plain(heap: &Heap, work: &mut Work, index: usize, word0: u64, word3: u64) {
    work.visited += 1;
    mark_proto(
        &heap.marks,
        &mut work.values,
        &mut work.last_proto,
        (word0 >> 32) as u32,
    );
    let first_slot = index + 2;
    let end_slot = first_slot + (((word3 >> 24) & 0xFF) as usize) / 2;
    let slots = heap.cells.get(first_slot..end_slot).unwrap_or(&[]);
    for &bits in slots.as_flattened() {
        push_slot(&heap.strings, work, Value(bits));
    }
}

#[inline(always)]
fn scan_array(heap: &mut Heap, work: &mut Work, word0: u64, elements: u32) {
    work.visited += 1;
    mark_proto(
        &heap.marks,
        &mut work.values,
        &mut work.last_array_proto,
        (word0 >> 32) as u32,
    );
    if elements == 0 {
        return;
    }
    match heap.elements.settle_raw(elements) {
        Some(ElementsKind::PackedValues(values)) => {
            for &value in values {
                push_slot(&heap.strings, work, value);
            }
        }
        Some(ElementsKind::Sparse(map)) => {
            for &value in map.values() {
                push_slot(&heap.strings, work, value);
            }
        }
        _ => {}
    }
}

#[inline(always)]
fn push_slot(strings: &StringArena, work: &mut Work, value: Value) {
    if !value.is_gc_managed() {
        return;
    }
    if let Some(id) = value.as_string()
        && strings.is_settled(id)
    {
        return;
    }
    work.values.push(value);
}

#[inline(always)]
fn mark_string(heap: &mut Heap, work: &mut Work, mut id: StringId) {
    while let Some(text) = heap.strings.settle(id) {
        let [first, second] = text.children();
        let Some(first) = first else {
            return;
        };
        if let Some(second) = second
            && !heap.strings.is_settled(second)
        {
            work.values.push(Value::from_string(second));
        }
        id = first;
    }
}

fn scan(heap: &mut Heap, work: &mut Work, id: ObjectId, header: &ObjHeader) {
    work.visited += 1;
    // Nearly all objects share a few prototypes, so this one has most likely been seen. Queueing
    // it for each of them would double the work for small objects.
    let proto = header
        .proto
        .filter(|proto| !heap.marks.contains(proto.raw()));
    heap.trace_cell(id, &ObjHeader { proto, ..*header }, work);
    if heap.settle_slots(id, header, work) {
        work.note_weak(id, header);
    }
}
