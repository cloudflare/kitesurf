// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::{collect, collect_due, collect_young};
use crate::heap::{Heap, ObjHeader, ObjectKind, SWEEP_STEP, SlabClass};
use crate::host::{HostHandle, HostHooks, NoopHostHooks};
use crate::value::{ObjectId, Value};

fn ordinary() -> ObjHeader {
    ObjHeader::new(ObjectKind::Ordinary)
}

#[test]
fn a_large_full_sweep_ends_in_steps_and_the_heap_does_not_grow() {
    if cfg!(feature = "gc_zeal") {
        return;
    }
    let mut heap = Heap::new();
    let mut hooks = NoopHostHooks;
    let mut head = heap.alloc_object(SlabClass::Class1, ordinary());
    for _ in 1..50_000 {
        let next = heap.alloc_object(SlabClass::Class1, ordinary());
        assert!(heap.set_inline(next, 0, Value::from_object(head)));
        head = next;
    }
    heap.roots.push(Value::from_object(head));
    let mut dead = None;
    for _ in 0..150_000 {
        let id = heap.alloc_object(SlabClass::Class1, ordinary());
        dead.get_or_insert(id);
    }
    let dead = dead.expect("dead object");
    for _ in 0..50_000 {
        heap.alloc_latin1(b"dead");
    }
    let mut at_once = heap.clone();
    collect_due(&mut heap, &[], &mut hooks);
    collect(&mut at_once, &[], &mut hooks);
    assert!(heap.is_sweeping());
    assert!(!heap.is_live(dead));
    let size = heap.live_bytes();
    let pages = heap.page_class.len();
    let mut steps = 0;
    while heap.is_sweeping() {
        let id = heap.alloc_object(SlabClass::Class1, ordinary());
        heap.roots.push(Value::from_object(id));
        if heap.live_bytes() >= heap.gc_threshold() {
            heap.sweep_step();
            steps += 1;
            assert!(heap.live_bytes() <= size, "heap grew after step {steps}");
        }
        assert_eq!(heap.miscounted(), []);
    }
    assert!(heap.live_bytes() <= size);
    assert!(steps >= 3, "{steps}");
    assert!(heap.longest_sweep_step() <= SWEEP_STEP * 4 + 1000);
    assert_eq!(heap.page_class.len(), pages);
    assert_eq!(heap.gc_threshold(), at_once.gc_threshold());
    assert_eq!(heap.miscounted(), []);
    let mut current = head;
    let mut live = 1;
    while let Some(prev) = heap.get_inline(current, 0).and_then(Value::as_object) {
        assert!(heap.is_live(current));
        current = prev;
        live += 1;
    }
    assert!(heap.is_live(current));
    assert_eq!(live, 50_000);
    heap.roots.truncate(1);
    collect(&mut heap, &[], &mut hooks);
    assert_eq!(heap.object_count(), 50_000);
    assert_eq!(heap.miscounted(), []);
}

#[test]
fn young_collections_always_sweep_at_once() {
    if cfg!(feature = "gc_zeal") {
        return;
    }
    let mut heap = Heap::new();
    let mut hooks = NoopHostHooks;
    let old = heap.alloc_object(SlabClass::Class0, ordinary());
    heap.roots.push(Value::from_object(old));
    collect(&mut heap, &[], &mut hooks);
    assert!(!heap.is_sweeping());
    let dead: Vec<ObjectId> = (0..1000)
        .map(|_| heap.alloc_object(SlabClass::Class0, ordinary()))
        .collect();
    let stats = collect_young(&mut heap, &[], &mut hooks);
    assert!(!heap.is_sweeping());
    assert_eq!(stats.objects_freed, 1000);
    for &id in &dead {
        assert!(!heap.is_live(id));
        assert_eq!(heap.kind_of(id), ObjectKind::Free);
    }
    assert_eq!(heap.object_count(), 1);
    assert_eq!(heap.miscounted(), []);
}

#[test]
fn the_embedder_hears_of_dead_wrappers_before_the_sweep() {
    if cfg!(feature = "gc_zeal") {
        return;
    }
    struct RecordingHooks {
        swept: Vec<HostHandle>,
    }
    impl HostHooks<()> for RecordingHooks {
        fn on_host_object_swept(&mut self, handle: HostHandle) {
            self.swept.push(handle);
        }
    }
    let mut heap = Heap::new();
    let mut live_wrappers = Vec::new();
    let mut dead_wrappers = Vec::new();
    for index in 0..100u32 {
        let mut header = ObjHeader::new(ObjectKind::Host);
        header.payload = u64::from(index);
        let id = heap.alloc_object(SlabClass::Class0, header);
        heap.watch_wrapper(id);
        if index < 50 {
            heap.roots.push(Value::from_object(id));
            live_wrappers.push(id);
        } else {
            dead_wrappers.push(id);
        }
    }
    let dead_ordinary: Vec<ObjectId> = (0..100)
        .map(|_| heap.alloc_object(SlabClass::Class0, ordinary()))
        .collect();
    let mut hooks = RecordingHooks { swept: Vec::new() };
    collect_due(&mut heap, &[], &mut hooks);
    assert!(heap.is_sweeping());
    let mut handles: Vec<u32> = hooks.swept.iter().map(|handle| handle.raw()).collect();
    handles.sort_unstable();
    assert_eq!(handles, (50..100).collect::<Vec<u32>>());
    for &id in &live_wrappers {
        assert!(heap.is_live(id));
    }
    for &id in dead_wrappers.iter().chain(&dead_ordinary) {
        assert!(!heap.is_live(id));
    }
    assert_eq!(heap.miscounted(), []);
    heap.complete_sweep();
    assert!(!heap.is_sweeping());
    assert_eq!(heap.object_count(), 50);
    assert_eq!(heap.miscounted(), []);
    let reported = hooks.swept.len();
    collect(&mut heap, &[], &mut hooks);
    assert_eq!(hooks.swept.len(), reported);
    assert_eq!(heap.object_count(), 50);
}

#[test]
fn dead_string_literals_are_not_resurrected_during_lazy_sweep() {
    if cfg!(feature = "gc_zeal") {
        return;
    }
    let mut heap = Heap::new();
    let hooks = &mut NoopHostHooks;
    let units: Vec<u16> = "literal-text".encode_utf16().collect();
    let literal = heap.strings.literal(&units);
    heap.roots.push(Value::from_string(literal));
    for _ in 0..100 {
        heap.alloc_object(SlabClass::Class0, ordinary());
    }
    heap.alloc_latin1(b"another dead string");
    heap.roots.truncate(0);
    collect_due(&mut heap, &[], hooks);
    assert!(heap.is_sweeping());
    let again = heap.strings.literal(&units);
    heap.complete_sweep();
    assert!(!heap.is_sweeping());
    assert!(heap.strings.get(again).is_some());
    assert_eq!(heap.strings.to_rust_string_lossy(again), "literal-text");
}

#[test]
fn trim_pages_keeps_young_objects_allocated_during_lazy_sweep() {
    if cfg!(feature = "gc_zeal") {
        return;
    }
    let mut heap = Heap::new();
    let hooks = &mut NoopHostHooks;
    for _ in 0..1000 {
        let id = heap.alloc_object(SlabClass::Class1, ordinary());
        heap.roots.push(Value::from_object(id));
    }
    for _ in 0..1400 {
        heap.alloc_object(SlabClass::Class1, ordinary());
    }
    collect_due(&mut heap, &[], hooks);
    assert!(heap.is_sweeping());
    let mut young = Vec::new();
    for index in 0..100 {
        let id = heap.alloc_object(SlabClass::Class1, ordinary());
        assert!(heap.set_inline(id, 0, Value::from_i32(index)));
        heap.roots.push(Value::from_object(id));
        young.push(id);
    }
    heap.complete_sweep();
    assert!(!heap.is_sweeping());
    for (index, &id) in young.iter().enumerate() {
        assert!(heap.is_live(id), "young {index}");
        let value = heap.get_inline(id, 0).and_then(Value::as_i32);
        assert_eq!(value, Some(index as i32));
    }
    assert_eq!(heap.miscounted(), []);
}
