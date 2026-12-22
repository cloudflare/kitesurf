// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Finds what is alive. A young collection takes every old value for alive and only reads the
//! old ones that were written to, because no others can refer to a young value.

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::heap::{
    ENTRIES_PER_PART, Edges, FLAG_CLEAN, Heap, ObjHeader, ObjectKind, RestOfList, Trace,
    payload_index,
};
use crate::value::{ObjectId, SymbolId, UpvalId, Value};

/// What marking does with the marks and with the lists of what was written to, before it follows
/// any reference.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Begin {
    /// Nothing counts as read, so the lists say nothing new.
    Afresh,
    /// The marks stay, and what is in the lists has to be read again.
    WithWritten,
    /// The marks and the lists stay. There only has to be a mark for what is new.
    Again,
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
    /// How many of `weak_maps` have been read. One that is written to later is added once more.
    /// That way marking can stop between two of them.
    pub(super) maps_read: usize,
    pub(super) visited: usize,
    /// All references that marking has followed, also those to something it had seen before. The
    /// time it takes depends on these, and not on the number of objects.
    pub(super) followed: usize,
    pub(super) values: Vec<Value>,
    pub(super) upvalues: Vec<UpvalId>,
    /// Long lists that have been read in part.
    /// The next part has to wait until everything in `values` has been followed.
    pub(crate) rests: Vec<RestOfList>,
    /// Objects that were written to after they had been read.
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
}

impl Work {
    pub(super) fn new(full: bool) -> Self {
        Self {
            full,
            ..Self::default()
        }
    }

    fn wake(&mut self, key: Value) {
        if self.waiting.is_empty() {
            return;
        }
        for value in self.waiting.remove(&key).into_iter().flatten() {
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

pub(super) fn add_roots(heap: &mut Heap, work: &mut Work, begin: Begin, extra_roots: &[Value]) {
    let written = heap.begin_collection(work, begin);
    work.again.extend(written);
    for roots in [heap.roots.values(), extra_roots, &heap.keep_during_job] {
        for &value in roots {
            work.value(value);
        }
    }
}

/// Keeps what is only known by looking through all slots. Marking in steps leaves this to its
/// end, because nothing before that depends on it.
pub(super) fn hold_shared(heap: &Heap, work: &mut Work) {
    hold_open_cells(heap, work);
    let symbols = &heap.symbols;
    for raw in symbols.candidates(work.full) {
        if symbols.get_raw(raw).is_some_and(|symbol| symbol.pinned) {
            let id = SymbolId(raw + SymbolId::WELL_KNOWN_COUNT - 1);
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

/// Marks until nothing is left, or until it has followed `end` references since the collection
/// began. Returns whether nothing is left.
pub(super) fn drain(heap: &mut Heap, work: &mut Work, end: usize) -> bool {
    while work.followed < end {
        if let Some(value) = work.values.pop() {
            mark(heap, work, value);
        } else if let Some(id) = work.upvalues.pop() {
            if let Some(cell) = heap.upvalues.settle(id.raw()) {
                cell.trace(work);
            }
        } else if let Some(rest) = work.rests.pop() {
            heap.read_rest(rest, work);
            // Numbers in a list are never queued, but looking at them takes some time as well.
            work.followed += ENTRIES_PER_PART / 16;
        } else if let Some(id) = work.again.pop() {
            read_again(heap, work, id);
        } else {
            return true;
        }
        work.followed += 1;
    }
    false
}

/// An object gets into the list when it has the flag, which it can have from the collection
/// before. If this one has not reached it yet, or has read it since, there is nothing to do.
fn read_again(heap: &mut Heap, work: &mut Work, id: ObjectId) {
    let is_clean = heap.get_word(id.raw(), 3) & u64::from(FLAG_CLEAN) != 0;
    if is_clean || !heap.marks.contains(id.raw()) {
        return;
    }
    heap.mark_clean(id);
    let header = heap.header(id);
    scan(heap, work, id, &header);
}

fn mark(heap: &mut Heap, work: &mut Work, value: Value) {
    if let Some(id) = value.as_object() {
        if let Some(header) = heap.settle_object(id) {
            work.wake(value);
            scan(heap, work, id, &header);
        }
    } else if let Some(id) = value.as_string() {
        if let Some(text) = heap.strings.settle(id) {
            text.trace(work);
        }
    } else if let Some(id) = value.as_bigint() {
        heap.bigints.settle(id.raw());
    } else if let Some(raw) = value.as_symbol().and_then(Heap::symbol_slot)
        && let Some(symbol) = heap.symbols.settle(raw)
    {
        symbol.trace(work);
        work.wake(value);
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
