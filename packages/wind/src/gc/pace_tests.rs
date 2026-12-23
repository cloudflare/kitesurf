// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Which kind of collection comes next, decided by what the last ones found. The gc_zeal build
//! does not ask, because it alternates between the two.

use super::GcStats;
use crate::heap::{Heap, ObjHeader, ObjectKind, SlabClass};
use crate::host::NoopHostHooks;
use crate::value::{ObjectId, Value};

fn collect(heap: &mut Heap) -> GcStats {
    super::collect(heap, &[], &mut NoopHostHooks)
}

fn collect_young(heap: &mut Heap) -> GcStats {
    super::collect_young(heap, &[], &mut NoopHostHooks)
}

fn object(heap: &mut Heap) -> ObjectId {
    heap.alloc_object(SlabClass::Class3, ObjHeader::new(ObjectKind::Ordinary))
}

fn waste(heap: &mut Heap, count: usize) {
    for _ in 0..count {
        object(heap);
    }
}

fn keep(heap: &mut Heap, count: usize) {
    for _ in 0..count {
        let id = object(heap);
        heap.roots.push(Value::from_object(id));
    }
}

/// A heap that has tried two young collections in vain, so the next three would be full ones
/// whatever happens in between.
fn disappointed() -> Heap {
    let mut heap = Heap::new();
    keep(&mut heap, 1000);
    collect(&mut heap);
    for _ in 0..2 {
        while heap.wants_full_collection() {
            keep(&mut heap, 1000);
            collect(&mut heap);
        }
        keep(&mut heap, 1000);
        collect_young(&mut heap);
        assert!(heap.wants_full_collection());
    }
    heap
}

#[test]
fn a_full_collection_that_finds_young_garbage_is_the_last_one() {
    let mut heap = disappointed();
    waste(&mut heap, 1000);
    keep(&mut heap, 400);
    assert_eq!(collect(&mut heap).objects_freed, 1000);
    assert!(!heap.wants_full_collection());
}

/// The bytes that a collection frees do not tell this case from the one above. Splay replaces
/// old nodes by new ones, and a young collection would read those for nothing.
#[test]
fn old_garbage_is_no_reason_to_try_a_young_collection() {
    let mut heap = disappointed();
    let count = heap.roots.len();
    heap.roots.truncate(count - 1000);
    keep(&mut heap, 1000);
    assert_eq!(collect(&mut heap).objects_freed, 1000);
    assert!(heap.wants_full_collection());
}

#[test]
fn old_objects_that_were_written_to_do_not_pass_for_survivors() {
    let mut heap = disappointed();
    for value in heap.roots.values().to_vec() {
        assert!(heap.set_inline(value.as_object().expect("object"), 0, Value::TRUE));
    }
    waste(&mut heap, 100);
    collect(&mut heap);
    assert!(!heap.wants_full_collection());
}

#[test]
fn strings_count_like_objects() {
    for survive in [false, true] {
        let mut heap = disappointed();
        keep(&mut heap, 100);
        for _ in 0..1000 {
            let text = heap.alloc_latin1(b"some text");
            if survive {
                heap.roots.push(Value::from_string(text));
            }
        }
        collect(&mut heap);
        assert_eq!(heap.wants_full_collection(), survive);
    }
}

#[test]
fn a_collection_with_nothing_new_changes_nothing() {
    let mut heap = disappointed();
    collect(&mut heap);
    collect(&mut heap);
    assert!(heap.wants_full_collection());
    collect(&mut heap);
    assert!(!heap.wants_full_collection());
}

/// Six of ten objects stay while a page loads, and none of those that it creates afterwards. What
/// the first part was like took three full collections in the second to be forgotten.
#[test]
fn a_page_that_has_loaded_goes_back_to_young_collections() {
    let mut heap = Heap::new();
    let mut fulls = [0; 2];
    for step in 0..500_000 {
        let has_loaded = step >= 200_000;
        if step % 10 < if has_loaded { 0 } else { 6 } {
            keep(&mut heap, 1);
        } else {
            waste(&mut heap, 1);
        }
        if heap.live_bytes() < heap.gc_threshold() {
            continue;
        }
        if heap.wants_full_collection() {
            collect(&mut heap);
            fulls[usize::from(has_loaded)] += 1;
        } else {
            collect_young(&mut heap);
        }
    }
    assert!(fulls[0] > 2 && fulls[1] <= 1, "{fulls:?}");
    // The loop can end between two collections. A young one finds all that is left, unless garbage
    // was taken for old.
    collect_young(&mut heap);
    assert_eq!(heap.object_count(), 120_000);
}
