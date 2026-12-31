// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Test builds look at the whole heap around every young collection. A write that the collector
//! did not hear about then fails the test that made it, and not some later one.

use alloc::vec::Vec;

use crate::collections::{FxHashMap, FxHashSet};

use crate::heap::bits::BitSet;
use crate::heap::{Edges, FLAG_CLEAN, Heap, ObjectKind, Trace, payload_index};
use crate::value::{ObjectId, UpvalId, Value};

use super::mark::waiting_key;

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
    waiting: FxHashMap<Value, Vec<Value>>,
}

impl<'a> Reached<'a> {
    fn new(heap: &'a Heap) -> Self {
        Self {
            heap,
            seen: FxHashSet::default(),
            queue: Vec::new(),
            waiting: FxHashMap::default(),
        }
    }

    fn reach(&mut self, value: Value) {
        let value = waiting_key(value);
        if value.is_gc_managed() && self.seen.insert(value) {
            assert!(self.heap.exists(value), "{value:?} was freed too early");
            self.queue.push(value);
        }
    }

    fn settled(&self, key: Value) -> bool {
        let key = waiting_key(key);
        if let Some(id) = key.as_string() {
            return !id.is_gc_managed() || self.seen.contains(&key);
        }
        if let Some(id) = key.as_symbol() {
            return !id.is_gc_managed() || self.seen.contains(&key);
        }
        !key.is_gc_managed() || self.seen.contains(&key)
    }

    fn read_weak_map(&mut self, payload: u32) {
        let heap = self.heap;
        let Some(map) = heap.weak_maps.get_raw(payload) else {
            return;
        };
        for (&key, &value) in &map.entries {
            if self.settled(key) {
                self.reach(value);
            } else {
                self.waiting
                    .entry(waiting_key(key))
                    .or_default()
                    .push(value);
            }
        }
    }

    fn wake(&mut self, value: Value) {
        let Some(woken) = self.waiting.remove(&waiting_key(value)) else {
            return;
        };
        for value in woken {
            self.reach(value);
        }
    }

    fn run(&mut self) {
        while let Some(value) = self.queue.pop() {
            let heap = self.heap;
            if let Some(id) = value.as_object() {
                let header = heap.header(id);
                heap.trace_object(id, &header, self);
                check_weak(heap, header.kind, header.flags, header.payload as u32);
                if header.kind == ObjectKind::WeakMap {
                    self.read_weak_map(payload_index(&header));
                }
            } else if let Some(text) = value.as_string().and_then(|id| heap.strings.get(id)) {
                text.trace(self);
            } else if let Some(symbol) = value.as_symbol().and_then(|id| heap.symbol(id)) {
                symbol.trace(self);
            }
            if value.as_object().is_some() || value.as_symbol().is_some() {
                self.wake(value);
            }
        }
    }
}

impl Edges for Reached<'_> {
    fn value(&mut self, value: Value) {
        self.reach(value);
    }

    fn upvalue(&mut self, id: UpvalId) {
        let cell = self.heap.upvalues.get_raw(id.raw());
        cell.expect("a captured variable was freed too early")
            .trace(self);
    }
}

/// Runs after a collection and before anything can take the place of what it freed. It
/// follows all references like a full collection would, and also reads the weak ones.
pub(super) fn nothing_reachable_was_freed(heap: &Heap, extra_roots: &[Value]) {
    let mut reached = Reached::new(heap);
    for roots in [
        heap.roots.values(),
        extra_roots,
        heap.keep_during_job.as_slice(),
    ] {
        for &value in roots {
            reached.reach(value);
        }
    }
    reached.run();
}

/// Verifies free-list uniqueness, disjointness, and `live_len` across every heap arena.
/// Skips `strings.dynamic` while an incremental string sweep is still in progress.
pub(crate) fn arenas_are_consistent(heap: &Heap) {
    if heap.strings.unswept.is_none() {
        heap.strings.dynamic.check_free_list_invariants("strings");
    }
    heap.symbols.check_free_list_invariants("symbols");
    heap.bigints.check_free_list_invariants("bigints");
    heap.elements.check_free_list_invariants("elements");
    heap.dicts.check_free_list_invariants("dicts");
    heap.closures.check_free_list_invariants("closures");
    heap.upvalues.check_free_list_invariants("upvalues");
    heap.array_buffers
        .check_free_list_invariants("array_buffers");
    heap.typed_arrays.check_free_list_invariants("typed_arrays");
    heap.maps.check_free_list_invariants("maps");
    heap.sets.check_free_list_invariants("sets");
    heap.weak_maps.check_free_list_invariants("weak_maps");
    heap.weak_sets.check_free_list_invariants("weak_sets");
    heap.weak_refs.check_free_list_invariants("weak_refs");
    heap.finalization_registries
        .check_free_list_invariants("finalization_registries");
    heap.proxies.check_free_list_invariants("proxies");
    heap.promises.check_free_list_invariants("promises");
    heap.native_slots.check_free_list_invariants("native_slots");
    heap.generators.check_free_list_invariants("generators");
    heap.arguments.check_free_list_invariants("arguments");
    heap.stack_traces.check_free_list_invariants("stack_traces");
}

/// Checks arena invariants and post-collection reachability after young or full sweeps.
/// Defers reachability when a lazy full sweep is still pending; `end_sweep` rechecks arenas.
pub(super) fn after_collection(heap: &Heap, extra_roots: &[Value]) {
    arenas_are_consistent(heap);
    if heap.unswept.is_none() {
        nothing_reachable_was_freed(heap, extra_roots);
    }
}

/// Fails when the collector reaches an object that the gray graph does not cover.
/// WeakRef targets rooted for the export and non-object keys marked with a strong map can make
/// the union larger than what the collector reaches; that direction is safe.
pub(super) fn gray_graph_matches_collector(
    heap: &Heap,
    pins: &[ObjectId],
    strong: &BitSet,
    gray_nodes: &[ObjectId],
) {
    let mut reached = Reached::new(heap);
    for roots in [heap.roots.values(), heap.keep_during_job.as_slice()] {
        for &value in roots {
            reached.reach(value);
        }
    }
    for &pin in pins {
        reached.reach(Value::from_object(pin));
    }
    reached.run();
    let gray: FxHashSet<u32> = gray_nodes.iter().map(|id| id.raw()).collect();
    for &value in &reached.seen {
        let Some(id) = value.as_object() else {
            continue;
        };
        assert!(
            strong.contains(id.raw()) || gray.contains(&id.raw()),
            "collector reaches {id:?} but the gray graph does not"
        );
    }
}

fn check_weak(heap: &Heap, kind: ObjectKind, flags: u16, payload: u32) {
    let kept = |value: Value| assert!(heap.exists(value), "{kind:?} still has {value:?}");
    match kind {
        ObjectKind::Closure if payload != 0 => {
            if flags & crate::heap::FLAG_INLINE_UPVALS != 0 {
                assert!(
                    crate::heap::UpvalListId::from_raw(payload).is_some(),
                    "inline closure upvalue list handle must be nonzero"
                );
            } else {
                let closure = heap.closures.get_raw(payload);
                assert!(
                    closure.is_some(),
                    "the data of a closure was freed too early"
                );
            }
        }
        ObjectKind::WeakMap => {
            let map = heap.weak_maps.get_raw(payload);
            for (&key, &value) in map.into_iter().flat_map(|map| &map.entries) {
                kept(key);
                kept(value);
            }
            if let Some(map) = map
                && !map.last_key.is_empty()
            {
                kept(map.last_key);
                kept(map.last_value);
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
