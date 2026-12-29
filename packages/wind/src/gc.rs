// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0


use crate::host::HostHooks;
#[cfg(test)]
mod gray_tests;
mod unrooted_string_tests;
#[cfg(test)]
mod unrooted_tests;
#[cfg(test)]
mod unrooted_key_tests;
#[cfg(test)]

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

        self.mark_work.trim();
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
    /// Total cells and slots freed.
    pub total_freed: usize,
    /// Live object cell bytes after sweep.
    pub live_bytes: usize,
}

/// Runs a full stop-the-world mark-sweep collection.
pub fn collect<V>(heap: &mut Heap, extra_roots: &[Value], host: &mut dyn HostHooks<V>) -> GcStats {
}

    heap: &mut Heap,
    host: &mut dyn HostHooks<V>,
}

        return;
    }
    }
}

    let mut work = core::mem::take(&mut heap.roots.mark_work);
    work.clear();
    work.full = full;
    work.cap_retained();
    heap.roots.mark_work = work;
}

impl Heap {
        let Some(mut data) = self.finalization_registries.get_raw_mut(index) else {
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
        assert!(!aliased);
    }
}
