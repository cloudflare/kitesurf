// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Non-moving mark-sweep collector with two generations. A mark outlives the collection that
//! set it: an object with one is old, and a young collection neither reads nor frees it.

use crate::heap::{Heap, payload_index};
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};

pub use gray::{GrayGraphParts, GrayGraphSnapshot};
pub(crate) use mark::{Begin, Work};
pub(crate) use steps::Marking;
use sweep::Sweep;
pub(crate) use sweep::free_contents;

#[cfg(test)]
mod check;
mod gray;
mod mark;
#[cfg(test)]
mod step_check;
#[cfg(test)]
mod step_tests;
pub(crate) mod steps;
mod sweep;
#[cfg(test)]
mod sweep_tests;
mod weak;
#[cfg(test)]
mod young_job_tests;
#[cfg(test)]
mod young_outside_tests;
#[cfg(test)]
mod young_tests;

/// Stack of GC roots with frame markers for RAII scopes.
#[derive(Clone, Debug, Default)]
pub struct RootStack {
    values: Vec<Value>,
    frames: Vec<usize>,
}

impl RootStack {
    /// Creates an empty root stack.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the number of rooted values.
    #[inline]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Returns `true` when no values are rooted.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Returns the rooted values in push order.
    #[inline]
    pub fn values(&self) -> &[Value] {
        &self.values
    }

    /// Pushes a rooted value.
    #[inline]
    pub fn push(&mut self, value: Value) {
        self.values.push(value);
    }

    /// Pops the most recently rooted value.
    #[inline]
    pub fn pop(&mut self) -> Option<Value> {
        self.values.pop()
    }

    /// Drops the values rooted since there were `len`. A loop can do this in every step, where
    /// opening and closing a frame would cost more than the step itself.
    #[inline]
    pub fn truncate(&mut self, len: usize) {
        self.values.truncate(len);
    }

    /// Records a new root frame and returns its base depth.
    pub fn push_frame(&mut self) -> usize {
        let base = self.values.len();
        self.frames.push(base);
        base
    }

    /// Pops a root frame back to `base`.
    pub fn pop_frame(&mut self, base: usize) {
        if self.frames.last() == Some(&base) {
            self.frames.pop();
        }
        self.values.truncate(base);
    }
}

/// RAII guard that roots values until it is dropped.
pub struct RootScope<'a> {
    heap: &'a mut Heap,
    base: usize,
}

impl<'a> RootScope<'a> {
    /// Opens a root scope on `heap`.
    pub fn new(heap: &'a mut Heap) -> Self {
        let base = heap.roots.push_frame();
        Self { heap, base }
    }

    /// Roots `value` and returns it.
    #[inline]
    pub fn root_val(&mut self, value: Value) -> Value {
        self.heap.roots.push(value);
        value
    }

    /// Roots `id` and returns it.
    #[inline]
    pub fn root_obj(&mut self, id: ObjectId) -> ObjectId {
        self.heap.roots.push(Value::from_object(id));
        id
    }

    /// Returns the number of values rooted by this scope.
    #[inline]
    pub fn depth(&self) -> usize {
        self.heap.roots.len().saturating_sub(self.base)
    }

    /// Borrows the guarded heap.
    #[inline]
    pub fn heap(&self) -> &Heap {
        self.heap
    }

    /// Mutably borrows the guarded heap.
    #[inline]
    pub fn heap_mut(&mut self) -> &mut Heap {
        self.heap
    }
}

impl Drop for RootScope<'_> {
    fn drop(&mut self) {
        self.heap.roots.pop_frame(self.base);
    }
}

/// Summary of one mark-sweep collection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GcStats {
    /// Whether old objects were collected too.
    pub full: bool,
    /// Objects whose references were read. A young collection reads those of an old object
    /// only when it was written to.
    pub objects_visited: usize,
    /// Object cells that the sweep looked at, which are the dead and the free ones in the pages
    /// that it had to go through.
    pub cells_swept: usize,
    /// Live object cells remaining after sweep.
    pub objects_live: usize,
    /// Object cells returned to free lists. A sweep in pieces frees most of them later, and those
    /// are not counted here or in the numbers below.
    pub objects_freed: usize,
    /// Dynamic strings freed.
    pub strings_freed: usize,
    /// Dynamic symbols freed.
    pub symbols_freed: usize,
    /// BigInts freed.
    pub bigints_freed: usize,
    /// Upvalue cells freed.
    pub upvalues_freed: usize,
    /// Closure data slots freed.
    pub closures_freed: usize,
    /// Total cells and slots freed.
    pub total_freed: usize,
    /// Live object cell bytes after sweep.
    pub live_bytes: usize,
    /// How often marking stopped before it was finished, which is never if it ran in one go.
    pub steps: usize,
    /// Most objects read without a stop, including those that the end of marking had left.
    pub longest_step: usize,
}

/// Runs a full stop-the-world mark-sweep collection.
pub fn collect<V>(heap: &mut Heap, extra_roots: &[Value], host: &mut dyn HostHooks<V>) -> GcStats {
    run(heap, extra_roots, host, true, Sweep::AtOnce)
}

/// Frees only what was created since the last collection, and keeps everything older. That is
/// always safe, but a dead old object stays until the next full collection.
#[cfg(test)]
pub(crate) fn collect_young<V>(
    heap: &mut Heap,
    extra_roots: &[Value],
    host: &mut dyn HostHooks<V>,
) -> GcStats {
    young(heap, extra_roots, host, Sweep::AtOnce)
}

/// Finds out what has died since the last collection, and keeps everything older. If there is a
/// lot of it, the steps after that free it.
pub(crate) fn mark_young<V>(
    heap: &mut Heap,
    extra_roots: &[Value],
    host: &mut dyn HostHooks<V>,
) -> GcStats {
    young(heap, extra_roots, host, Sweep::InPieces)
}

fn young<V>(
    heap: &mut Heap,
    extra_roots: &[Value],
    host: &mut dyn HostHooks<V>,
    how: Sweep,
) -> GcStats {
    // Marking in steps has forgotten which objects are old. Doing nothing is always safe, and a
    // complete collection would not be, because the caller left out the roots with a mark.
    if heap.marking.is_some() {
        return GcStats::default();
    }
    let stats = run(heap, extra_roots, host, false, how);
    #[cfg(test)]
    check::nothing_reachable_was_freed(heap, extra_roots);
    stats
}

/// Alternates between the two kinds, so that everything is old as soon as something else is
/// created. Any write that the collector does not hear about then leaves a freed value behind.
#[cfg(feature = "gc_zeal")]
pub(crate) fn collect_before_allocation(heap: &mut Heap) {
    let host = &mut crate::host::NoopHostHooks;
    let count = heap.alloc_count();
    if steps::take_tiny_step::<()>(heap, host) {
        return;
    }
    if count.is_multiple_of(2) {
        run::<()>(heap, &[], host, true, Sweep::AtOnce);
        return;
    }
    run::<()>(heap, &[], host, false, Sweep::AtOnce);
    // Reading the whole heap again each time would make the tests take twice as long. The check
    // of the writes runs every time, and finds a mistake before anything is freed.
    #[cfg(test)]
    if count % 16 == 1 {
        check::nothing_reachable_was_freed(heap, &[]);
    }
}

fn run<V>(
    heap: &mut Heap,
    extra_roots: &[Value],
    host: &mut dyn HostHooks<V>,
    full: bool,
    how: Sweep,
) -> GcStats {
    heap.complete_sweep();
    #[cfg(test)]
    if !full {
        check::every_write_was_noted(heap);
    }
    // Whatever a collection in steps has marked by now can be dead again. Who asks for one in
    // one go, like a test of weak references, wants to know exactly.
    if full {
        heap.marking = None;
    }
    debug_assert!(heap.marking.is_none());
    let bytes_before = heap.live_bytes();
    let mut work = Work::new(full);
    let begin = match full {
        true => Begin::Afresh,
        false => Begin::WithWritten,
    };
    mark::add_roots(heap, &mut work, begin, extra_roots);
    mark::hold_shared(heap, &mut work);
    weak::mark_all(heap, &mut work);
    weak::forget_dead(heap, &work);
    sweep::sweep(heap, &work, host, bytes_before, how)
}

impl Heap {
    /// Queues one cleanup job for `registry` when it holds collected targets.
    /// The queue is weak: a collection drops registries that died before their job ran.
    pub(crate) fn queue_finalization_cleanup(&mut self, registry: ObjectId) {
        let index = payload_index(&self.header(registry));
        let Some(mut data) = self.finalization_registries.get_raw_mut(index) else {
            return;
        };
        if data.queued || data.ready.is_empty() {
            return;
        }
        data.queued = true;
        self.pending_finalizations
            .push(Value::from_object(registry));
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod regression_tests {
    use super::{RootScope, collect};
    use crate::heap::{Heap, ObjHeader, ObjectKind, SlabClass, WeakMapData};
    use crate::host::NoopHostHooks;
    use crate::value::Value;

    #[test]
    fn weak_map_dead_key_does_not_alias_recycled_object() {
        let mut heap = Heap::new();
        let mut hooks = NoopHostHooks;
        let (map, key) = {
            let mut scope = RootScope::new(&mut heap);
            let key = scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
            scope.root_obj(key);
            let value = scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
            scope.root_obj(value);
            let raw = scope.heap_mut().weak_maps.alloc_raw(WeakMapData {
                entries: [(Value::from_object(key), Value::from_object(value))]
                    .into_iter()
                    .collect(),
            });
            let mut header = ObjHeader::new(ObjectKind::WeakMap);
            header.payload = u64::from(raw);
            let map = scope.heap_mut().alloc_object(SlabClass::Class0, header);
            scope.root_obj(map);
            (map, key)
        };
        collect(&mut heap, &[Value::from_object(map)], &mut hooks);
        let raw = heap.header(map).payload as u32;
        assert!(!heap.is_live(key));
        let entries = heap
            .weak_maps
            .get_raw(raw)
            .map_or(0, |data| data.entries.len());
        assert_eq!(entries, 0);
        let recycled = {
            let mut scope = RootScope::new(&mut heap);
            scope.root_obj(map);
            scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary))
        };
        let aliased = heap
            .weak_maps
            .get_raw(raw)
            .is_some_and(|data| data.entries.contains_key(&Value::from_object(recycled)));
        assert!(!aliased);
    }
}
