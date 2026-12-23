// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Finds what is alive. A young collection takes every old value for alive and only reads the
//! old ones that were written to, because no others can refer to a young value.

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::heap::{Edges, Heap, ObjHeader, ObjectKind, Trace, payload_index};
use crate::value::{ChunkId, ObjectId, SymbolId, UpvalId, Value};

use super::code::ReachedCode;

/// What a collection still has to look at, and the weak collections it came across. Those are
/// dealt with at the end, when it is known what has died.
#[derive(Default)]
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
    values: Vec<Value>,
    upvalues: Vec<UpvalId>,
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

    fn wake(&mut self, key: Value) {
        if self.waiting.is_empty() {
            return;
        }
        for value in self.waiting.remove(&waiting_key(key)).into_iter().flatten() {
            self.value(value);
        }
    }

    #[inline(never)]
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

pub(super) fn add_roots(heap: &mut Heap, work: &mut Work, extra_roots: &[Value]) {
    for id in heap.begin_collection(work) {
        heap.mark_clean(id);
        let header = heap.header(id);
        scan(heap, work, id, &header);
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
