// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Test builds look at the whole heap around every young collection. A write that the collector
//! did not hear about then fails the test that made it, and not some later one.

use rustc_hash::FxHashSet;

use crate::heap::{Edges, FLAG_CLEAN, Heap, ObjectKind, Trace};
use crate::value::{ObjectId, UpvalId, Value};

/// A value that was written to since the last collection is old as well.
/// The marks alone do not tell that.
pub(crate) fn is_old(heap: &Heap, value: Value) -> bool {
    if let Some(id) = value.as_string().filter(|id| id.is_gc_managed()) {
        return heap.strings.is_old(id);
    }
    if let Some(raw) = value.as_symbol().and_then(Heap::symbol_slot) {
        return heap.symbols.is_old(raw);
    }
    heap.is_settled(value)
}

/// Fails for a young value. The holder is only known for what lies in an object itself, as the
/// arenas do not know who owns a slot.
struct OnlyOld<'a> {
    heap: &'a Heap,
    holder: Option<(ObjectId, ObjectKind)>,
}

impl Edges for OnlyOld<'_> {
    fn value(&mut self, value: Value) {
        let holder = self.holder;
        assert!(
            is_old(self.heap, value),
            "the collector was not told that {holder:?} was given {value:?}"
        );
    }

    fn upvalue(&mut self, id: UpvalId) {
        assert!(
            self.heap.upvalues.is_old(id.raw()),
            "the collector was not told about the captured variable {id:?}"
        );
    }

    fn weak(&mut self, target: Value) {
        self.value(target);
    }
}

/// A value that was freed before it was stored needs a root, and not a report. Without this check
/// the next collection would skip it, and the one after that would blame the write.
struct OnlyAlive<'a> {
    heap: &'a Heap,
    id: ObjectId,
}

impl Edges for OnlyAlive<'_> {
    fn value(&mut self, value: Value) {
        let id = self.id;
        assert!(
            self.heap.exists(value),
            "{id:?} was given {value:?}, which was freed before"
        );
    }

    fn upvalue(&mut self, _: UpvalId) {}
}

/// Runs before a young collection. Even if the young value is also reachable in another way, and
/// so survives, this finds the missing report.
pub(super) fn every_write_was_noted(heap: &Heap) {
    heap.check_buffer_owners();
    for raw in 0..heap.cells.len() as u32 {
        if !heap.marks.contains(raw) {
            continue;
        }
        let Some(id) = ObjectId::from_raw(raw) else {
            continue;
        };
        let header = heap.header(id);
        assert_ne!(header.kind, ObjectKind::Free, "{id:?} is marked and free");
        if heap.get_word(raw, 3) & u64::from(FLAG_CLEAN) == 0 {
            assert!(
                heap.written.contains(&id),
                "{id:?} is neither clean nor listed"
            );
            heap.trace_cell(id, &header, &mut OnlyAlive { heap, id });
            continue;
        }
        let holder = Some((id, header.kind));
        heap.trace_cell(id, &header, &mut OnlyOld { heap, holder });
        assert!(heap.knows_slots(id, &header), "{holder:?} has a new slot");
    }
    let mut edges = OnlyOld { heap, holder: None };
    heap.trace_clean_slots(&mut edges);
    let maps = heap.weak_maps.iter_live();
    for (_, map) in maps.filter(|&(raw, _)| heap.weak_maps.is_clean(raw)) {
        map.entries.iter().for_each(|(&key, &value)| {
            edges.value(key);
            edges.value(value);
        });
    }
    let sets = heap.weak_sets.iter_live();
    for (_, set) in sets.filter(|&(raw, _)| heap.weak_sets.is_clean(raw)) {
        set.entries.iter().for_each(|&value| edges.value(value));
    }
    let refs = heap.weak_refs.iter_live();
    for (_, data) in refs.filter(|&(raw, _)| heap.weak_refs.is_clean(raw)) {
        data.target.into_iter().for_each(|value| edges.value(value));
    }
}

struct Reached<'a> {
    heap: &'a Heap,
    seen: FxHashSet<Value>,
    queue: Vec<Value>,
}

impl Edges for Reached<'_> {
    fn value(&mut self, value: Value) {
        if value.is_gc_managed() && self.seen.insert(value) {
            assert!(self.heap.exists(value), "{value:?} was freed too early");
            self.queue.push(value);
        }
    }

    fn upvalue(&mut self, id: UpvalId) {
        let cell = self.heap.upvalues.get_raw(id.raw());
        cell.expect("a captured variable was freed too early")
            .trace(self);
    }
}

/// Runs after a young collection and before anything can take the place of what it freed. It
/// follows all references like a full collection would, and also reads the weak ones.
pub(super) fn nothing_reachable_was_freed(heap: &Heap, extra_roots: &[Value]) {
    let mut reached = Reached {
        heap,
        seen: FxHashSet::default(),
        queue: Vec::new(),
    };
    for roots in [heap.roots.values(), extra_roots, &heap.keep_during_job] {
        roots.iter().for_each(|&value| reached.value(value));
    }
    while let Some(value) = reached.queue.pop() {
        if let Some(id) = value.as_object() {
            let header = heap.header(id);
            heap.trace_object(id, &header, &mut reached);
            check_weak(heap, header.kind, header.payload as u32);
        } else if let Some(text) = value.as_string().and_then(|id| heap.strings.get(id)) {
            text.trace(&mut reached);
        } else if let Some(symbol) = value.as_symbol().and_then(|id| heap.symbol(id)) {
            symbol.trace(&mut reached);
        }
    }
}

fn check_weak(heap: &Heap, kind: ObjectKind, payload: u32) {
    let kept = |value: Value| assert!(heap.exists(value), "{kind:?} still has {value:?}");
    match kind {
        ObjectKind::Closure if payload != 0 => {
            let closure = heap.closures.get_raw(payload);
            assert!(
                closure.is_some(),
                "the data of a closure was freed too early"
            );
        }
        ObjectKind::WeakMap => {
            let map = heap.weak_maps.get_raw(payload);
            for (&key, &value) in map.into_iter().flat_map(|map| &map.entries) {
                kept(key);
                kept(value);
            }
        }
        ObjectKind::WeakSet => {
            let set = heap.weak_sets.get_raw(payload);
            for &value in set.into_iter().flat_map(|set| &set.entries) {
                kept(value);
            }
        }
        ObjectKind::WeakRef => {
            let target = heap.weak_refs.get_raw(payload).and_then(|data| data.target);
            target.into_iter().for_each(kept);
        }
        _ => {}
    }
}
