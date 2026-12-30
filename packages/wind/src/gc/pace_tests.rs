// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Which kind of collection comes next, decided by what the last ones found. The gc_zeal build
//! does not ask, because it alternates between the two.

use alloc::format;
use alloc::vec::Vec;

use super::GcStats;
use crate::builtins::typed_array::view::alloc_external_buffer;
use crate::heap::{Heap, ObjHeader, ObjectKind, SlabClass};
use crate::host::{HostHandle, NoopHostHooks};
use crate::value::{ObjectId, Value};
use crate::vm::Vm;
use crate::{DefaultHost, Engine};

fn collect(heap: &mut Heap) -> GcStats {
    super::collect(heap, &[], &mut NoopHostHooks)
}

fn collect_young(heap: &mut Heap) -> GcStats {
    super::collect_young(heap, &[], &mut NoopHostHooks)
}

fn run(vm: &mut Vm, source: &str) -> Value {
    vm.eval_source(source, &mut DefaultHost)
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn object(heap: &mut Heap) -> ObjectId {
    heap.alloc_object(SlabClass::Class4, ObjHeader::new(ObjectKind::Ordinary))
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

#[test]
fn short_lived_array_and_shared_buffers_collect_in_time() {
    for ctor in ["ArrayBuffer", "SharedArrayBuffer"] {
        let mut engine = Engine::new().expect("engine");
        let vm = &mut engine.realm_mut().vm;
        let source = format!(
            "let sum = 0; for (let i = 0; i < 32; i++) {{ let b = new {ctor}(1024 * 1024); \
             new Uint8Array(b)[b.byteLength - 1] = 1; sum += b.byteLength; }} sum"
        );
        assert_eq!(run(vm, &source), Value::from_i32(32 * 1024 * 1024));
        assert!(vm.heap.gc_count() > 0);
        assert!(vm.heap.buffer_bytes() <= 8 * 1024 * 1024);
        assert!(vm.heap.miscounted().is_empty());
    }
}

#[test]
fn buffers_do_not_inflate_object_room_for_owned_or_external() {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    run(
        vm,
        "var keep = []; for (let i = 0; i < 40000; i++) keep.push({ a: i, b: i + 1 }); 0",
    );
    vm.collect_garbage(&mut DefaultHost);
    let base_room = vm.heap.full_gc_threshold() - vm.heap.live_bytes();
    run(
        vm,
        "var ab = new ArrayBuffer(32 * 1024 * 1024); \
         new Uint8Array(ab)[ab.byteLength - 1] = 1; 0",
    );
    vm.collect_garbage(&mut DefaultHost);
    assert_eq!(vm.heap.buffer_bytes(), 32 * 1024 * 1024);
    assert!(vm.heap.full_gc_threshold() - vm.heap.live_bytes() < base_room + 64 * 1024);
    run(vm, "ab = null; 0");
    let ext = alloc_external_buffer(
        vm,
        HostHandle::new(1),
        32 << 20,
        0,
        false,
        false,
        false,
        None,
    );
    let atom = vm.atoms.intern("ab");
    vm.declare_global(atom, Value::from_object(ext), true);
    vm.collect_garbage(&mut DefaultHost);
    assert_eq!(vm.heap.buffer_bytes(), 32 << 20);
    assert!(vm.heap.full_gc_threshold() - vm.heap.live_bytes() < base_room + 64 * 1024);
    for i in 2..=17 {
        alloc_external_buffer(
            vm,
            HostHandle::new(i),
            1 << 20,
            0,
            false,
            false,
            false,
            None,
        );
        if vm.heap.gc_due() {
            vm.collect_due(&mut DefaultHost);
        }
    }
    assert!(vm.heap.buffer_bytes() <= (32 + 8) << 20);
    assert!(vm.heap.miscounted().is_empty());
}

#[test]
fn promoted_dead_buffers_trigger_full_collection_below_object_full_at() {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    run(
        vm,
        "var keep = []; for (let i = 0; i < 100000; i++) keep.push({ a: i, b: i + 1 });
         var prev = null; 0",
    );
    vm.collect_garbage(&mut DefaultHost);
    let value = run(
        vm,
        "for (let i = 0; i < 12; i++) {
             let b = new ArrayBuffer(2 * 1024 * 1024);
             new Uint8Array(b)[b.byteLength - 1] = 1;
             for (let j = 0; j < 25000; j++) ({ x: j });
             prev = b;
         } prev.byteLength",
    );
    assert_eq!(value, Value::from_i32(2 * 1024 * 1024));
    assert!(vm.heap.buffer_bytes() <= 12 * 1024 * 1024);
    assert!(vm.heap.miscounted().is_empty());
}

#[test]
fn written_old_objects_that_die_do_not_count_as_young_deaths() {
    let mut heap = disappointed();
    let count = heap.roots.len();
    let written: Vec<ObjectId> = heap.roots.values()[count - 1000..]
        .iter()
        .map(|value| value.as_object().expect("object"))
        .collect();
    for id in written {
        assert!(heap.set_inline(id, 0, Value::TRUE));
    }
    heap.roots.truncate(count - 1000);
    keep(&mut heap, 1000);
    let stats = collect(&mut heap);
    assert_eq!(stats.objects_freed, 1000);
    assert_eq!(heap.became_old, 1000);
    assert!(heap.wants_full_collection());
}

#[test]
fn mixed_written_old_deaths_and_survivors_keep_young_accounting_exact() {
    let mut heap = disappointed();
    let count = heap.roots.len();
    let written: Vec<ObjectId> = heap.roots.values()[count - 1000..]
        .iter()
        .map(|value| value.as_object().expect("object"))
        .collect();
    for id in written {
        assert!(heap.set_inline(id, 0, Value::TRUE));
    }
    heap.roots.truncate(count - 500);
    keep(&mut heap, 300);
    waste(&mut heap, 100);
    let stats = collect(&mut heap);
    assert_eq!(stats.objects_freed, 600);
    assert_eq!(heap.became_old, 300);
    assert!(heap.wants_full_collection());
    let survivor = heap.roots.values()[count - 501]
        .as_object()
        .expect("object");
    let young = object(&mut heap);
    assert!(heap.set_inline(survivor, 0, Value::from_object(young)));
    collect_young(&mut heap);
    assert!(heap.is_live(young));
}
