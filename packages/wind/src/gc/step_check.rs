// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Test builds check marking in steps in two places: whether every write to something that was read
//! has been reported, and at the end whether a complete marking would have found anything else.

use rustc_hash::FxHashSet;

use crate::heap::{Edges, FLAG_CLEAN, Heap, ObjectKind, Trace};
use crate::value::{ObjectId, UpvalId, Value};

/// How many steps go by between two checks of all writes. Each check reads the whole heap, and a
/// mistake is still there a few steps later.
const STEPS_PER_CHECK: usize = 8;

/// Whether marking has reached a value. Something that was written to since then has lost its
/// mark, unless it is an object, but it is in a list.
fn is_reached(heap: &Heap, value: Value) -> bool {
    if let Some(id) = value.as_string().filter(|id| id.is_gc_managed()) {
        return heap.strings.is_old(id);
    }
    if let Some(raw) = value.as_symbol().and_then(Heap::symbol_slot) {
        return heap.symbols.is_old(raw);
    }
    heap.is_settled(value)
}

/// Fails for a value that marking has neither reached nor queued. It will not come back to the
/// holder, so it could only find that value by chance.
struct OnlyKnown<'a> {
    heap: &'a Heap,
    queued: FxHashSet<Value>,
    upvalues: FxHashSet<UpvalId>,
    holder: Option<(ObjectId, ObjectKind)>,
}

impl Edges for OnlyKnown<'_> {
    fn value(&mut self, value: Value) {
        let holder = self.holder;
        assert!(
            is_reached(self.heap, value) || self.queued.contains(&value),
            "marking was not told that {holder:?} was given {value:?}"
        );
    }

    fn upvalue(&mut self, id: UpvalId) {
        let is_known = self.heap.upvalues.is_old(id.raw()) || self.upvalues.contains(&id);
        assert!(is_known, "marking was not told of the variable {id:?}");
    }
}

/// Collects what is still to come from lists that have been read in part.
struct Queued<'a>(&'a mut FxHashSet<Value>);

impl Edges for Queued<'_> {
    fn value(&mut self, value: Value) {
        self.0.insert(value);
    }

    fn upvalue(&mut self, _: UpvalId) {}
}

/// Runs before a step. Even if marking would still find the value in another way, this tells which
/// write was not reported.
pub(super) fn no_write_was_missed(heap: &Heap) {
    let Some(marking) = heap.marking.as_ref() else {
        return;
    };
    if !marking.steps.is_multiple_of(STEPS_PER_CHECK) {
        return;
    }
    let work = &marking.work;
    let listed: FxHashSet<ObjectId> = heap.written.iter().chain(&work.again).copied().collect();
    let mut queued: FxHashSet<Value> = work.values.iter().copied().collect();
    for &rest in &work.rests {
        heap.trace_rest(rest, &mut Queued(&mut queued));
    }
    let mut edges = OnlyKnown {
        heap,
        queued,
        upvalues: work.upvalues.iter().copied().collect(),
        holder: None,
    };
    heap.trace_clean_slots(&mut edges);
    let marked = (0..heap.cells.len() as u32).filter(|&raw| heap.marks.contains(raw));
    for id in marked.filter_map(ObjectId::from_raw) {
        let header = heap.header(id);
        if heap.get_word(id.raw(), 3) & u64::from(FLAG_CLEAN) == 0 {
            assert!(listed.contains(&id), "{id:?} is neither clean nor listed");
            continue;
        }
        edges.holder = Some((id, header.kind));
        heap.trace_cell(id, &header, &mut edges);
        let holder = edges.holder;
        assert!(heap.knows_slots(id, &header), "{holder:?} has a new slot");
    }
}

/// Follows all references from the roots without looking at any mark.
struct Everything<'a> {
    heap: &'a Heap,
    seen: FxHashSet<Value>,
    queue: Vec<Value>,
    holder: Option<Value>,
}

impl Edges for Everything<'_> {
    fn value(&mut self, value: Value) {
        if value.is_gc_managed() && self.seen.insert(value) {
            let holder = self.holder;
            assert!(
                self.heap.is_settled(value),
                "{value:?} is reachable from {holder:?} and has no mark"
            );
            self.queue.push(value);
        }
    }

    fn upvalue(&mut self, id: UpvalId) {
        let holder = self.holder;
        let is_marked = self.heap.upvalues.is_clean(id.raw());
        assert!(is_marked, "{id:?} of {holder:?} has no mark");
        if let Some(cell) = self.heap.upvalues.get_raw(id.raw()) {
            cell.trace(self);
        }
    }
}

/// Runs when marking in steps believes to be done, and before anything is freed. The complete
/// marking it compares with shares nothing with it but the lists of what refers to what.
pub(super) fn everything_reachable_is_marked(heap: &Heap, extra_roots: &[Value]) {
    let mut found = Everything {
        heap,
        seen: FxHashSet::default(),
        queue: Vec::new(),
        holder: None,
    };
    for roots in [heap.roots.values(), extra_roots, &heap.keep_during_job] {
        roots.iter().for_each(|&value| found.value(value));
    }
    let mut weak_maps = Vec::new();
    loop {
        while let Some(value) = found.queue.pop() {
            found.holder = Some(value);
            follow(heap, value, &mut found, &mut weak_maps);
        }
        // A key can turn up after its map, and then the value counts as well.
        // So this goes on until a look at all maps finds nothing new.
        for &map in &weak_maps {
            found.holder = Some(Value::from_object(map));
            let data = heap.weak_maps.get_raw(heap.header(map).payload as u32);
            let entries = data.into_iter().flat_map(|data| &data.entries);
            for (key, &value) in entries {
                if !key.is_gc_managed() || found.seen.contains(key) {
                    found.value(value);
                }
            }
        }
        if found.queue.is_empty() {
            return;
        }
    }
}

fn follow(heap: &Heap, value: Value, found: &mut Everything<'_>, weak_maps: &mut Vec<ObjectId>) {
    if let Some(id) = value.as_object() {
        let header = heap.header(id);
        assert_ne!(header.kind, ObjectKind::Free, "{id:?} is free");
        assert!(heap.knows_slots(id, &header), "{id:?} has an unread slot");
        heap.trace_object(id, &header, found);
        if header.kind == ObjectKind::WeakMap {
            weak_maps.push(id);
        }
    } else if let Some(text) = value.as_string().and_then(|id| heap.strings.get(id)) {
        text.trace(found);
    } else if let Some(symbol) = value.as_symbol().and_then(|id| heap.symbol(id)) {
        symbol.trace(found);
    }
}
