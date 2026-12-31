// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Non-moving mark-sweep collector with two generations. A mark outlives the collection that
//! set it: an object with one is old, and a young collection neither reads nor frees it.

use alloc::vec::Vec;

use crate::heap::{Heap, payload_index};
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};

pub(crate) use code::{Code, ReachedCode};
pub use gray::{GrayGraphParts, GrayGraphSnapshot};
pub(crate) use mark::{FilteredEdges, Work, revisit_generators};

#[cfg(all(test, not(feature = "gc_zeal")))]
mod burst_tests;
#[cfg(test)]
pub(crate) mod check;
#[cfg(test)]
pub(crate) use check::is_old;
mod code;
mod gray;
#[cfg(test)]
mod gray_tests;
#[cfg(all(test, not(feature = "gc_zeal")))]
mod lazy_sweep_tests;
mod mark;
#[cfg(all(test, not(feature = "gc_zeal")))]
mod pace_tests;
#[cfg(all(test, not(feature = "gc_zeal")))]
mod part_tests;
mod sweep;
mod weak;
#[cfg(test)]
mod unrooted_string_tests;
#[cfg(test)]
mod unrooted_tests;
#[cfg(test)]
mod unrooted_key_tests;
#[cfg(test)]
mod young_job_tests;
#[cfg(test)]
mod young_outside_tests;
#[cfg(test)]
mod young_tests;

/// Stack of GC roots with frame markers for RAII scopes.
#[derive(Default)]
pub struct RootStack {
    values: Vec<Value>,
    frames: Vec<usize>,
    // Collector scratch. It lives here because the heap's field pattern in `trace.rs` names
    // every field, and this one starts empty on clone.
    mark_work: Work,
}

impl Clone for RootStack {
    fn clone(&self) -> Self {
        Self {
            values: self.values.clone(),
            frames: self.frames.clone(),
            mark_work: Work::default(),
        }
    }
}

impl core::fmt::Debug for RootStack {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RootStack")
            .field("values", &self.values)
            .field("frames", &self.frames)
            .finish()
    }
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

    /// Overwrites a pre-reserved root slot so a lazy heap buffer stays rooted across
    /// inner loop root truncations without pushing a new slot on the root stack.
    #[inline]
    pub(crate) fn set(&mut self, index: usize, value: Value) {
        if let Some(slot) = self.values.get_mut(index) {
            *slot = value;
        }
    }

    /// A built-in can root every element of a large array for a moment.
    /// That is no reason to keep the room for them.
    pub(crate) fn trim(&mut self) {
        crate::heap::trim_list(&mut self.values);
        self.mark_work.trim();
    }

    /// Returns the number of open root frames.
    pub fn frame_len(&self) -> usize {
        self.frames.len()
    }

    /// Restores the values and frames to a snapshot taken at `len` values and `frames` frames.
    pub fn restore(&mut self, len: usize, frames: usize) {
        self.values.truncate(len);
        self.frames.truncate(frames);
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
    /// Object cells returned to free lists.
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
    /// Chunks of code freed. They are not part of `total_freed`.
    pub chunks_freed: usize,
    /// Total cells and slots freed.
    pub total_freed: usize,
    /// Live object cell bytes after sweep.
    pub live_bytes: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Young,
    Full,
    /// An embedder that asks for a collection wants memory back, and does so when the page is
    /// idle. The program itself most likely needs the same room again.
    FullAndTrim,
}

/// Runs a full stop-the-world mark-sweep collection.
pub fn collect<V>(heap: &mut Heap, extra_roots: &[Value], host: &mut dyn HostHooks<V>) -> GcStats {
    let stats = run(heap, extra_roots, host, Kind::FullAndTrim, None);
    #[cfg(test)]
    check::after_collection(heap, extra_roots);
    stats
}

/// Runs a full collection because the heap has grown, and not because somebody asked for it.
pub(crate) fn collect_due<V>(
    heap: &mut Heap,
    extra_roots: &[Value],
    host: &mut dyn HostHooks<V>,
) -> GcStats {
    let stats = run(heap, extra_roots, host, Kind::Full, None);
    #[cfg(test)]
    check::after_collection(heap, extra_roots);
    stats
}

/// Runs a full collection that frees code as well. `extra_roots` must leave out the constants,
/// because those of dead code go together with it. `asked` says that an embedder wants it.
pub(crate) fn collect_with_code<V>(
    heap: &mut Heap,
    extra_roots: &[Value],
    host: &mut dyn HostHooks<V>,
    asked: bool,
    code: Code<'_>,
) -> GcStats {
    let kind = if asked { Kind::FullAndTrim } else { Kind::Full };
    let stats = run(heap, extra_roots, host, kind, Some(code));
    #[cfg(test)]
    check::after_collection(heap, extra_roots);
    stats
}

/// Frees only what was created since the last collection, and keeps everything older. That is
/// always safe, but a dead old object stays until the next full collection.
pub(crate) fn collect_young<V>(
    heap: &mut Heap,
    extra_roots: &[Value],
    host: &mut dyn HostHooks<V>,
) -> GcStats {
    let stats = run(heap, extra_roots, host, Kind::Young, None);
    #[cfg(test)]
    check::after_collection(heap, extra_roots);
    stats
}

/// Alternates between the two kinds, so that everything is old as soon as something else is
/// created. Any write that the collector does not hear about then leaves a freed value behind.
#[cfg(feature = "gc_zeal")]
pub(crate) fn collect_before_allocation(heap: &mut Heap) {
    let host = &mut crate::host::NoopHostHooks;
    let count = heap.alloc_count();
    if count.is_multiple_of(2) {
        let kind = if cfg!(feature = "lazy_sweep_zeal") {
            Kind::Full
        } else {
            Kind::FullAndTrim
        };
        run::<()>(heap, &[], host, kind, None);
        #[cfg(test)]
        if count.is_multiple_of(32) {
            check::after_collection(heap, &[]);
        }
        return;
    }
    run::<()>(heap, &[], host, Kind::Young, None);
    // Reading the whole heap again each time would make the tests take twice as long. The check
    // of the writes runs every time, and finds a mistake before anything is freed.
    #[cfg(test)]
    if count % 32 == 1 {
        check::after_collection(heap, &[]);
    }
}

fn run<V>(
    heap: &mut Heap,
    extra_roots: &[Value],
    host: &mut dyn HostHooks<V>,
    kind: Kind,
    code: Option<Code<'_>>,
) -> GcStats {
    if heap.unswept.is_some() {
        heap.complete_sweep();
    }
    let full = kind != Kind::Young;
    #[cfg(test)]
    if !full {
        check::every_write_was_noted(heap);
    }
    let bytes_before = heap.live_bytes();
    let buffers_before = heap.buffer_bytes();
    let mut work = core::mem::take(&mut heap.roots.mark_work);
    work.clear();
    work.full = full;
    mark::add_roots(heap, &mut work, extra_roots);
    let chunks_freed = match code {
        Some(code) => code.mark_and_sweep(heap, &mut work),
        None => {
            weak::mark_all(heap, &mut work);
            0
        }
    };
    weak::forget_dead(heap, &work);
    let young_died = full && heap.enough_young_died();
    let stats =
        if kind == Kind::Full && heap.try_begin_sweep(bytes_before, buffers_before, young_died) {
            GcStats {
                full: true,
                objects_visited: work.visited,
                chunks_freed,
                objects_live: heap.object_count(),
                live_bytes: heap.live_bytes(),
                ..GcStats::default()
            }
        } else {
            let stats = GcStats {
                chunks_freed,
                ..sweep::sweep(heap, &work, host)
            };
            if full {
                heap.trim(kind == Kind::FullAndTrim);
            }
            heap.finish_collection(full, bytes_before, buffers_before, young_died);
            stats
        };
    work.cap_retained();
    heap.roots.mark_work = work;
    stats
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
                ..WeakMapData::default()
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
