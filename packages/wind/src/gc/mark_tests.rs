// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use alloc::{format, vec};
use alloc::vec::Vec;

use crate::gc::young_tests::{engine, run};
use crate::gc::{RootScope, collect, collect_young};
use crate::heap::{
    ClosureData, ElementsKind, FLAG_EXTENSIBLE, FLAG_SHARED_ELEMENTS, Phase, PromiseData,
    SlabClass, UpvalueCell, WeakMapData,
};
use crate::host::NoopHostHooks;

#[path = "mark_async_tests.rs"]
mod async_tests;

#[test]
fn drain_marks_fast_paths_wakes_lazy_weak_entries_and_restores_static_slot() {
    let mut heap = Heap::new();
    let mut hooks = NoopHostHooks;
    let (holder, key1, key2, weak_val, array, promise, text) = {
        let mut scope = RootScope::new(&mut heap);
        let key1 = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(key1);
        let key2 = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(key2);
        let weak_val = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(weak_val);

        let map1 = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::WeakMap));
        scope.root_obj(map1);
        let map1_raw = scope.heap_mut().weak_maps.alloc_raw(WeakMapData {
            entries: [(Value::from_object(key1), Value::from_object(key2))]
                .into_iter()
                .collect(),
            ..WeakMapData::default()
        });
        scope.heap_mut().set_payload(map1, u64::from(map1_raw));

        let map2 = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::WeakMap));
        scope.root_obj(map2);
        let map2_raw = scope.heap_mut().weak_maps.alloc_raw(WeakMapData {
            entries: [(Value::from_object(key2), Value::from_object(weak_val))]
                .into_iter()
                .collect(),
            ..WeakMapData::default()
        });
        scope.heap_mut().set_payload(map2, u64::from(map2_raw));

        let text = scope.heap_mut().alloc_latin1(b"mark-fast-path");
        scope.root_val(Value::from_string(text));
        let array = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Array));
        scope.root_obj(array);
        let elems = scope
            .heap_mut()
            .alloc_elements(ElementsKind::PackedValues(vec![Value::from_string(text)]));
        let mut arr_header = scope.heap().header(array);
        arr_header.elements = Some(elems);
        scope.heap_mut().set_header(array, &arr_header);

        let promise = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Promise));
        scope.root_obj(promise);
        let prom_raw = scope.heap_mut().promises.alloc_raw(PromiseData {
            phase: Phase::Fulfilled(Value::from_object(key1)),
            ..PromiseData::default()
        });
        scope.heap_mut().set_payload(promise, u64::from(prom_raw));

        let holder = scope
            .heap_mut()
            .alloc_object(SlabClass::Class2, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(holder);
        assert!(
            scope
                .heap_mut()
                .set_inline(holder, 0, Value::from_object(map1))
        );
        assert!(
            scope
                .heap_mut()
                .set_inline(holder, 1, Value::from_object(map2))
        );
        assert!(
            scope
                .heap_mut()
                .set_inline(holder, 2, Value::from_object(array))
        );
        assert!(
            scope
                .heap_mut()
                .set_inline(holder, 3, Value::from_object(promise))
        );
        (holder, key1, key2, weak_val, array, promise, text)
    };
    let stats = collect(&mut heap, &[Value::from_object(holder)], &mut hooks);
    assert_eq!(stats.objects_freed, 0);
    assert_eq!(stats.objects_visited, 8);
    assert!(heap.is_live(key1) && heap.is_live(key2) && heap.is_live(weak_val));
    assert!(heap.is_live(array) && heap.is_live(promise));
    assert!(heap.strings.get(text).is_some());
    assert_eq!(heap.miscounted(), []);
    MARK_WORK.with(|slot| {
        let work = slot.borrow();
        assert!(work.values.is_empty() && work.values.capacity() == 0);
        assert!(work.gray.is_empty() && work.gray.capacity() == 0);
        assert!(work.waiting.is_none());
    });
}

#[test]
fn filtered_edges_skip_settled_old_refs_and_keep_young_refs() {
    let mut heap = Heap::new();
    let mut hooks = NoopHostHooks;
    let (old_target, old_text, holder, elems, other) = {
        let mut scope = RootScope::new(&mut heap);
        let old_target = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(old_target);
        let old_text = scope.heap_mut().alloc_latin1(b"old-text");
        scope.root_val(Value::from_string(old_text));
        let holder = scope
            .heap_mut()
            .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Array));
        scope.root_obj(holder);
        let elems = scope
            .heap_mut()
            .alloc_elements(ElementsKind::PackedValues(Vec::new()));
        let mut arr_header = scope.heap().header(holder);
        arr_header.elements = Some(elems);
        scope.heap_mut().set_header(holder, &arr_header);
        let other = scope
            .heap_mut()
            .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(other);
        (old_target, old_text, holder, elems, other)
    };
    collect(
        &mut heap,
        &[
            Value::from_object(old_target),
            Value::from_string(old_text),
            Value::from_object(holder),
            Value::from_object(other),
        ],
        &mut hooks,
    );
    let (young_obj, young_text, young_sym) = {
        let mut scope = RootScope::new(&mut heap);
        scope.root_obj(old_target);
        scope.root_val(Value::from_string(old_text));
        scope.root_obj(holder);
        scope.root_obj(other);
        let young_obj = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        let young_text = scope.heap_mut().alloc_latin1(b"young-text");
        let young_sym = scope.heap_mut().alloc_symbol(Some(young_text), false);
        (young_obj, young_text, young_sym)
    };
    assert!(heap.set_inline(holder, 0, Value::from_object(old_target)));
    assert!(heap.set_inline(holder, 1, Value::from_string(old_text)));
    assert!(heap.set_inline(other, 0, Value::from_object(young_obj)));
    assert!(heap.set_inline(other, 1, Value::from_symbol(young_sym)));
    if let Some(mut slot) = heap.elements.get_mut(elems)
        && let ElementsKind::PackedValues(values) = &mut *slot
    {
        values.resize(500, Value::from_object(old_target));
        values.resize(1000, Value::from_string(old_text));
        values.push(Value::from_string(young_text));
    }
    let mut work = Work::new();
    add_roots(&mut heap, &mut work, &[]);
    assert_eq!(work.values.len(), 3);
    assert!(work.values.capacity() < 64);
    drain(&mut heap, &mut work);
    assert!(heap.is_settled(Value::from_object(young_obj)));
    assert!(heap.is_settled(Value::from_string(young_text)));
    assert!(heap.is_settled(Value::from_symbol(young_sym)));
}

#[test]
fn add_roots_drains_at_threshold_to_bound_mark_stack() {
    let mut heap = Heap::new();
    let mut hooks = NoopHostHooks;
    let (arr1, elems1, arr2) = {
        let mut scope = RootScope::new(&mut heap);
        let arr1 = scope
            .heap_mut()
            .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Array));
        scope.root_obj(arr1);
        let elems1 = scope
            .heap_mut()
            .alloc_elements(ElementsKind::PackedValues(Vec::new()));
        let mut arr_header = scope.heap().header(arr1);
        arr_header.elements = Some(elems1);
        scope.heap_mut().set_header(arr1, &arr_header);
        let arr2 = scope
            .heap_mut()
            .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(arr2);
        (arr1, elems1, arr2)
    };
    collect(
        &mut heap,
        &[Value::from_object(arr1), Value::from_object(arr2)],
        &mut hooks,
    );
    let young_obj = {
        let mut scope = RootScope::new(&mut heap);
        scope.root_obj(arr1);
        scope.root_obj(arr2);
        scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary))
    };
    if let Some(mut slot) = heap.elements.get_mut(elems1)
        && let ElementsKind::PackedValues(values) = &mut *slot
    {
        values.resize(4500, Value::from_object(young_obj));
    }
    assert!(heap.set_inline(arr1, 0, Value::from_object(young_obj)));
    assert!(heap.set_inline(arr2, 0, Value::from_object(young_obj)));
    let mut work = Work::new();
    add_roots(&mut heap, &mut work, &[]);
    assert!(work.values.is_empty());
    assert!(heap.is_settled(Value::from_object(young_obj)));
}

#[test]
fn young_collection_keeps_filtered_refs_and_wakes_weak_map() {
    let mut heap = Heap::new();
    let mut hooks = NoopHostHooks;
    let (holder, elems, map, map_raw) = {
        let mut scope = RootScope::new(&mut heap);
        let holder = scope
            .heap_mut()
            .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Array));
        scope.root_obj(holder);
        let elems = scope
            .heap_mut()
            .alloc_elements(ElementsKind::PackedValues(Vec::new()));
        let mut arr_header = scope.heap().header(holder);
        arr_header.elements = Some(elems);
        scope.heap_mut().set_header(holder, &arr_header);
        let map = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::WeakMap));
        scope.root_obj(map);
        let map_raw = scope.heap_mut().weak_maps.alloc_raw(WeakMapData::default());
        scope.heap_mut().set_payload(map, u64::from(map_raw));
        (holder, elems, map, map_raw)
    };
    collect(
        &mut heap,
        &[Value::from_object(holder), Value::from_object(map)],
        &mut hooks,
    );
    let (young_key, young_val) = {
        let mut scope = RootScope::new(&mut heap);
        scope.root_obj(holder);
        scope.root_obj(map);
        let young_val = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(young_val);
        let young_key = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        (young_key, young_val)
    };
    if let Some(mut slot) = heap.elements.get_mut(elems)
        && let ElementsKind::PackedValues(values) = &mut *slot
    {
        values.push(Value::from_object(young_key));
    }
    if let Some(mut map_data) = heap.weak_maps.get_raw_mut(map_raw) {
        map_data
            .entries
            .insert(Value::from_object(young_key), Value::from_object(young_val));
    }
    collect_young(
        &mut heap,
        &[Value::from_object(holder), Value::from_object(map)],
        &mut hooks,
    );
    assert!(heap.is_live(young_key));
    assert!(heap.is_live(young_val));
    assert_eq!(heap.miscounted(), []);
}

#[test]
fn inline_flat_and_compound_strings_keep_rope_and_slice_children_alive() {
    let mut heap = Heap::new();
    let mut hooks = NoopHostHooks;
    let (holder, flat, rope, left, right, slice, parent, flattened, dead) = {
        let mut scope = RootScope::new(&mut heap);
        let flat = scope.heap_mut().alloc_latin1(b"flat-string-value");
        scope.root_val(Value::from_string(flat));
        let left = scope.heap_mut().alloc_latin1(b"left-part-0123456789");
        scope.root_val(Value::from_string(left));
        let right = scope.heap_mut().alloc_latin1(b"right-part-0123456789");
        scope.root_val(Value::from_string(right));
        let rope = scope.heap_mut().strings.rope(left, right);
        scope.root_val(Value::from_string(rope));
        let parent = scope.heap_mut().alloc_latin1(&[b'a'; 128]);
        scope.root_val(Value::from_string(parent));
        let slice = scope.heap_mut().strings.slice_view(parent, 10, 80);
        scope.root_val(Value::from_string(slice));
        let flattened = scope.heap_mut().strings.rope(left, right);
        scope.heap_mut().strings.flatten(flattened);
        scope.root_val(Value::from_string(flattened));
        let dead = scope.heap_mut().alloc_latin1(b"dead-string");
        scope.root_val(Value::from_string(dead));
        let holder = scope
            .heap_mut()
            .alloc_object(SlabClass::Class2, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(holder);
        for (slot, id) in [flat, rope, slice, flattened].into_iter().enumerate() {
            assert!(
                scope
                    .heap_mut()
                    .set_inline(holder, slot as u8, Value::from_string(id))
            );
        }
        (
            holder, flat, rope, left, right, slice, parent, flattened, dead,
        )
    };
    let stats = collect(&mut heap, &[Value::from_object(holder)], &mut hooks);
    assert_eq!(stats.strings_freed, 1);
    assert!(heap.strings.get(dead).is_none());
    for id in [flat, rope, left, right, slice, parent, flattened] {
        assert!(heap.strings.get(id).is_some());
    }
    assert_eq!(heap.miscounted(), []);
    let stats = collect(&mut heap, &[], &mut hooks);
    assert_eq!(stats.strings_freed, 7);
    for id in [flat, rope, left, right, slice, parent, flattened] {
        assert!(heap.strings.get(id).is_none());
    }
    assert_eq!(heap.miscounted(), []);
    let (holder2, reused) = {
        let mut scope = RootScope::new(&mut heap);
        let reused = scope.heap_mut().alloc_latin1(b"reused-flat-slot");
        scope.root_val(Value::from_string(reused));
        let holder2 = scope
            .heap_mut()
            .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(holder2);
        assert!(
            scope
                .heap_mut()
                .set_inline(holder2, 0, Value::from_string(reused))
        );
        (holder2, reused)
    };
    collect(&mut heap, &[Value::from_object(holder2)], &mut hooks);
    assert!(heap.strings.get(reused).is_some());
    assert_eq!(heap.miscounted(), []);

    let (tail_holder, tail) = {
        let mut scope = RootScope::new(&mut heap);
        let piece = scope.heap_mut().alloc_latin1(b"c");
        let mut acc = scope.heap_mut().alloc_latin1(&[b'b'; 80]);
        for _ in 0..8 {
            acc = scope.heap_mut().strings.concat(acc, piece).expect("tail");
        }
        scope.root_val(Value::from_string(acc));
        let tail_holder = scope
            .heap_mut()
            .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(tail_holder);
        assert!(
            scope
                .heap_mut()
                .set_inline(tail_holder, 0, Value::from_string(acc))
        );
        (tail_holder, acc)
    };
    assert!(!heap.strings.buffers.is_empty());
    collect(&mut heap, &[Value::from_object(tail_holder)], &mut hooks);
    assert!(heap.strings.get(tail).is_some());
    let expected = format!("{}{}", "b".repeat(80), "c".repeat(8));
    assert_eq!(heap.strings.to_rust_string_lossy(tail), expected);
    assert_eq!(heap.miscounted(), []);
    collect(&mut heap, &[], &mut hooks);
    assert!(heap.strings.get(tail).is_none());
    assert!(heap.strings.buffers.is_empty());
    assert_eq!(heap.miscounted(), []);
}

#[test]
fn elements_has_values_tracks_numeric_skip_and_promotion_paths() {
    let mut heap = Heap::new();
    let mut hooks = NoopHostHooks;
    let (num_arr, num_elems, empty_arr, empty_elems, sparse_arr, sparse_elems, none_arr) = {
        let mut scope = RootScope::new(&mut heap);
        let num_arr = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Array));
        scope.root_obj(num_arr);
        let num_elems = scope
            .heap_mut()
            .alloc_elements(ElementsKind::PackedI32(vec![1, 2, 3]));
        let mut header = scope.heap().header(num_arr);
        header.elements = Some(num_elems);
        scope.heap_mut().set_header(num_arr, &header);
        let empty_arr = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Array));
        scope.root_obj(empty_arr);
        let empty_elems = scope.heap_mut().alloc_elements(ElementsKind::Empty);
        let mut header = scope.heap().header(empty_arr);
        header.elements = Some(empty_elems);
        scope.heap_mut().set_header(empty_arr, &header);
        let sparse_arr = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Array));
        scope.root_obj(sparse_arr);
        let sparse_elems = scope
            .heap_mut()
            .alloc_elements(ElementsKind::PackedI32(vec![10, 20]));
        let mut header = scope.heap().header(sparse_arr);
        header.elements = Some(sparse_elems);
        scope.heap_mut().set_header(sparse_arr, &header);
        let none_arr = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Array));
        scope.root_obj(none_arr);
        assert!(scope.heap().header(none_arr).elements.is_none());
        (
            num_arr,
            num_elems,
            empty_arr,
            empty_elems,
            sparse_arr,
            sparse_elems,
            none_arr,
        )
    };
    let roots = [
        Value::from_object(num_arr),
        Value::from_object(empty_arr),
        Value::from_object(sparse_arr),
        Value::from_object(none_arr),
    ];
    collect(&mut heap, &roots, &mut hooks);
    let (child_set, child_push, child_sparse) = {
        let mut scope = RootScope::new(&mut heap);
        scope.root_obj(num_arr);
        scope.root_obj(empty_arr);
        scope.root_obj(sparse_arr);
        scope.root_obj(none_arr);
        let child_set = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(child_set);
        let child_push = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(child_push);
        let child_sparse = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(child_sparse);
        assert!(
            scope
                .heap_mut()
                .elements
                .set_elem(num_elems, 3, Value::from_object(child_set))
        );
        assert_eq!(
            scope
                .heap_mut()
                .push_element(empty_elems, Value::from_object(child_push)),
            Value::from_i32(1)
        );
        {
            let Some(mut kind) = scope.heap_mut().elements.get_mut(sparse_elems) else {
                panic!("missing sparse elements");
            };
            kind.make_sparse(2);
            kind.set(5000, Value::from_object(child_sparse));
        }
        (child_set, child_push, child_sparse)
    };
    collect_young(&mut heap, &roots, &mut hooks);
    assert!(heap.is_live(child_set) && heap.is_live(child_push) && heap.is_live(child_sparse));
    collect(&mut heap, &roots, &mut hooks);
    assert!(heap.is_live(child_set) && heap.is_live(child_push) && heap.is_live(child_sparse));
    assert_eq!(heap.miscounted(), []);
    collect(&mut heap, &[], &mut hooks);
    for id in [
        num_arr,
        empty_arr,
        sparse_arr,
        none_arr,
        child_set,
        child_push,
        child_sparse,
    ] {
        assert!(!heap.is_live(id));
    }
    assert_eq!(heap.miscounted(), []);
}

#[test]
fn plain_closure_upvalue_batch_and_overflow_object_fast_paths() {
    let mut heap = Heap::new();
    let mut hooks = NoopHostHooks;
    let (holder, closure, overflow_obj, objects, u_str, ov_str) = {
        let mut scope = RootScope::new(&mut heap);
        let mut objects = Vec::new();
        for _ in 0..7 {
            let id = scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
            scope.root_obj(id);
            objects.push(id);
        }
        let inline_child = objects[0];
        let env_obj = objects[1];
        let home_obj = objects[2];
        let u_obj0 = objects[3];
        let u_obj1 = objects[4];
        let u_obj2 = objects[5];
        let ov_obj = objects[6];
        let u_str = scope.heap_mut().alloc_latin1(b"upval-flat");
        scope.root_val(Value::from_string(u_str));
        let ov_str = scope.heap_mut().alloc_latin1(b"overflow-flat");
        scope.root_val(Value::from_string(ov_str));
        let closure = scope
            .heap_mut()
            .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Closure));
        scope.root_obj(closure);
        assert!(
            scope
                .heap_mut()
                .set_inline(closure, 0, Value::from_object(inline_child))
        );
        let u0 = scope
            .heap_mut()
            .alloc_upvalue(UpvalueCell::closed(Value::from_object(u_obj0)));
        let u1 = scope
            .heap_mut()
            .alloc_upvalue(UpvalueCell::closed(Value::from_object(u_obj1)));
        let u2 = scope
            .heap_mut()
            .alloc_upvalue(UpvalueCell::closed(Value::from_object(u_obj2)));
        let u3 = scope
            .heap_mut()
            .alloc_upvalue(UpvalueCell::closed(Value::from_string(u_str)));
        let upvalues = scope.heap_mut().upval_lists.alloc_slice(&[u0, u1, u2, u3]);
        let closure_index = scope.heap_mut().alloc_closure(ClosureData {
            env: Some(env_obj),
            upvalues,
            home: Some(home_obj),
        });
        scope
            .heap_mut()
            .set_payload(closure, u64::from(closure_index));
        let overflow_obj = scope
            .heap_mut()
            .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(overflow_obj);
        let overflow = scope.heap_mut().alloc_overflow(&[
            Value::from_object(ov_obj),
            Value::from_string(ov_str),
            Value::from_i32(7),
            Value::UNDEFINED,
        ]);
        let mut header = scope.heap().header(overflow_obj);
        header.aux = overflow.raw();
        scope.heap_mut().set_header(overflow_obj, &header);
        let holder = scope
            .heap_mut()
            .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(holder);
        assert!(
            scope
                .heap_mut()
                .set_inline(holder, 0, Value::from_object(closure))
        );
        assert!(
            scope
                .heap_mut()
                .set_inline(holder, 1, Value::from_object(overflow_obj))
        );
        (holder, closure, overflow_obj, objects, u_str, ov_str)
    };
    let stats = collect(&mut heap, &[Value::from_object(holder)], &mut hooks);
    assert_eq!(stats.objects_freed, 0);
    assert_eq!(stats.objects_visited, 10);
    assert!(heap.is_live(holder) && heap.is_live(closure) && heap.is_live(overflow_obj));
    for id in objects {
        assert!(heap.is_live(id));
    }
    assert!(heap.strings.get(u_str).is_some());
    assert!(heap.strings.get(ov_str).is_some());
    assert_eq!(heap.miscounted(), []);
}

#[test]
fn inline_fulfilled_promise_marks_object_and_flat_string_payloads() {
    let mut heap = Heap::new();
    let mut hooks = NoopHostHooks;
    let (holder, target, text) = {
        let mut scope = RootScope::new(&mut heap);
        let target = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(target);
        let text = scope.heap_mut().alloc_latin1(b"inline-promise-text");
        scope.root_val(Value::from_string(text));
        let p_obj = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Promise));
        scope.root_obj(p_obj);
        let mut header = scope.heap().header(p_obj);
        header.aux_u32 = PROMISE_INLINE_FULFILLED;
        scope.heap_mut().set_header(p_obj, &header);
        scope
            .heap_mut()
            .set_payload(p_obj, Value::from_object(target).to_bits());
        let p_str = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Promise));
        scope.root_obj(p_str);
        let mut header = scope.heap().header(p_str);
        header.aux_u32 = PROMISE_INLINE_FULFILLED;
        scope.heap_mut().set_header(p_str, &header);
        scope
            .heap_mut()
            .set_payload(p_str, Value::from_string(text).to_bits());
        let holder = scope
            .heap_mut()
            .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(holder);
        assert!(
            scope
                .heap_mut()
                .set_inline(holder, 0, Value::from_object(p_obj))
        );
        assert!(
            scope
                .heap_mut()
                .set_inline(holder, 1, Value::from_object(p_str))
        );
        (holder, target, text)
    };
    let stats = collect(&mut heap, &[Value::from_object(holder)], &mut hooks);
    assert_eq!(stats.objects_freed, 0);
    assert_eq!(stats.objects_visited, 4);
    assert!(heap.is_live(target));
    assert!(heap.strings.get(text).is_some());
    assert_eq!(heap.miscounted(), []);
}

#[test]
fn js_dense_add_promotion_and_rope_survive_full_gc() {
    let mut engine = engine();
    let out = run(
        &mut engine,
        r#"(() => {
            const nums = [1, 2, 3];
            const wide = { a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, g: 7, h: 8,
                i: { tag: 9 }, j: 'z'.repeat(80) };
            const head = 'x'.repeat(70);
            const tail = 'y'.repeat(70);
            const joined = head + tail;
            const sub = joined.slice(10, 120);
            full();
            nums.push({ v: 42 });
            nums.unshift({ v: 99 });
            const mk = (x) => () => x.v;
            const fn = mk({ v: 7 });
            young();
            churn();
            full();
            churn();
            full();
            return `${nums[0].v},${nums[4].v},${wide.i.tag},` +
                `${wide.j.length},${sub.length},${sub[0]},${fn()}`;
        })()"#,
    );
    assert_eq!(out, "99,42,9,80,110,x,7");
    let tail = run(
        &mut engine,
        r#"(() => {
            let s = 'p'.repeat(80);
            for (let k = 0; k < 20; k++) s += 'q';
            full();
            churn();
            full();
            return `${s.length},${s[99]}`;
        })()"#,
    );
    assert_eq!(tail, "100,q");
}

#[test]
fn drain_fast_marks_shared_array_owner_and_reclaims_when_unreachable() {
    let mut heap = Heap::new();
    let mut hooks = NoopHostHooks;
    let (owner, elems, a1, a2) = {
        let mut scope = RootScope::new(&mut heap);
        let owner = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Array));
        scope.root_obj(owner);
        let elems = scope
            .heap_mut()
            .alloc_elements(ElementsKind::PackedI32(vec![10, 20, 30, 40]));
        let mut owner_header = scope.heap().header(owner);
        owner_header.shape = ShapeId::DENSE_ARRAY;
        owner_header.elements = Some(elems);
        owner_header.flags = FLAG_EXTENSIBLE;
        scope.heap_mut().set_header(owner, &owner_header);
        scope.heap_mut().elements.mark_shared(elems);
        let a1 = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Array));
        scope.root_obj(a1);
        let mut a1_header = scope.heap().header(a1);
        a1_header.shape = ShapeId::DENSE_ARRAY;
        a1_header.elements = Some(elems);
        a1_header.payload = u64::from(owner.raw());
        a1_header.flags = FLAG_EXTENSIBLE | FLAG_SHARED_ELEMENTS;
        scope.heap_mut().set_header(a1, &a1_header);
        let a2 = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Array));
        scope.root_obj(a2);
        let mut a2_header = scope.heap().header(a2);
        a2_header.shape = ShapeId::DENSE_ARRAY;
        a2_header.elements = Some(elems);
        a2_header.payload = u64::from(owner.raw());
        a2_header.flags = FLAG_EXTENSIBLE | FLAG_SHARED_ELEMENTS;
        scope.heap_mut().set_header(a2, &a2_header);
        (owner, elems, a1, a2)
    };
    let roots = [Value::from_object(a1), Value::from_object(a2)];
    for _ in 0..2 {
        collect_young(&mut heap, &roots, &mut hooks);
        collect(&mut heap, &roots, &mut hooks);
        assert!(heap.is_live(a1));
        assert!(heap.is_live(a2));
        assert!(heap.is_live(owner));
        assert!(matches!(
            heap.elements.get(elems),
            Some(ElementsKind::PackedI32(values)) if values.as_slice() == [10, 20, 30, 40]
        ));
        assert_eq!(heap.miscounted(), []);
    }
    collect(&mut heap, &[], &mut hooks);
    assert!(!heap.is_live(a1));
    assert!(!heap.is_live(a2));
    assert!(!heap.is_live(owner));
    assert!(heap.elements.get(elems).is_none());
    assert_eq!(heap.miscounted(), []);
}

#[test]
fn drain_full_in_handles_batches_pending_scan_dirty_protos_and_waiting() {
    let mut heap = Heap::new();
    let mut hooks = NoopHostHooks;
    let (proto_a, proto_b, leaves, old_nodes, dirty_leaf, weak_val, weak_map, elems, root) = {
        let mut scope = RootScope::new(&mut heap);
        let proto_a = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(proto_a);
        let proto_b = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(proto_b);
        let mut leaves = Vec::new();
        for _ in 0..6 {
            let id = scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
            scope.root_obj(id);
            leaves.push(id);
        }
        let mut old_nodes = Vec::new();
        let mut node_header = ObjHeader::new(ObjectKind::Ordinary);
        node_header.proto = Some(proto_a);
        for &leaf in &leaves {
            let id = scope
                .heap_mut()
                .alloc_object(SlabClass::Class1, node_header);
            scope.root_obj(id);
            assert!(scope.heap_mut().set_inline(id, 0, Value::from_object(leaf)));
            old_nodes.push(id);
        }
        let dirty_leaf = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(dirty_leaf);
        let weak_val = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(weak_val);
        let weak_map = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::WeakMap));
        scope.root_obj(weak_map);
        let weak_raw = scope.heap_mut().weak_maps.alloc_raw(WeakMapData::default());
        scope.heap_mut().set_payload(weak_map, u64::from(weak_raw));
        let root = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Array));
        scope.root_obj(root);
        let mut values = Vec::new();
        values.extend(old_nodes[0..4].iter().map(|&id| Value::from_object(id)));
        values.push(Value::from_object(weak_map));
        values.push(Value::UNDEFINED);
        values.extend(old_nodes[4..6].iter().map(|&id| Value::from_object(id)));
        let elems = scope
            .heap_mut()
            .alloc_elements(ElementsKind::PackedValues(values));
        let mut root_header = scope.heap().header(root);
        root_header.elements = Some(elems);
        scope.heap_mut().set_header(root, &root_header);
        (
            proto_a, proto_b, leaves, old_nodes, dirty_leaf, weak_val, weak_map, elems, root,
        )
    };
    collect(
        &mut heap,
        &[
            Value::from_object(root),
            Value::from_object(proto_b),
            Value::from_object(dirty_leaf),
            Value::from_object(weak_val),
        ],
        &mut hooks,
    );
    let dirty_node = {
        let mut scope = RootScope::new(&mut heap);
        scope.root_obj(root);
        scope.root_obj(proto_b);
        scope.root_obj(dirty_leaf);
        scope.root_obj(weak_val);
        let mut hdr_with_proto_b = ObjHeader::new(ObjectKind::Ordinary);
        hdr_with_proto_b.proto = Some(proto_b);
        scope.heap_mut().alloc_pair_object(
            hdr_with_proto_b,
            Value::from_object(dirty_leaf),
            Value::UNDEFINED,
        )
    };
    assert!(
        heap.elements
            .overwrite(elems, 5, Value::from_object(dirty_node))
            .is_some()
    );
    assert_eq!(
        heap.get_word(dirty_node.raw(), 3) & u64::from(FLAG_CLEAN),
        0
    );
    let clean_batch = [
        old_nodes[0].raw(),
        old_nodes[1].raw(),
        old_nodes[2].raw(),
        old_nodes[3].raw(),
    ];
    let (proto_diff, and3) =
        super::prefetch_batch(heap.cells.as_slice(), &clean_batch, proto_a.raw());
    assert_eq!(proto_diff, 0);
    assert_ne!(and3 & u64::from(FLAG_CLEAN), 0);
    let mixed_batch = [
        old_nodes[0].raw(),
        dirty_node.raw(),
        old_nodes[1].raw(),
        old_nodes[2].raw(),
    ];
    let (proto_diff, and3) =
        super::prefetch_batch(heap.cells.as_slice(), &mixed_batch, proto_a.raw());
    assert_ne!(proto_diff, 0);
    assert_eq!(and3 & u64::from(FLAG_CLEAN), 0);
    let boundary = [(heap.cells.len() - 2) as u32, u32::MAX];
    let _ = super::prefetch_batch(heap.cells.as_slice(), &boundary, proto_a.raw());

    let mut work = Work::new();
    work.full = true;
    add_roots(&mut heap, &mut work, &[Value::from_object(root)]);
    work.wait_for_key(Value::from_object(dirty_leaf), Value::from_object(weak_val));
    super::drain_full_in(&mut heap, &mut work);
    assert!(work.gray.is_empty() && work.values.is_empty());
    assert_eq!(work.weak_maps.len(), 1);
    assert!(!work.has_waiting());
    assert_eq!(work.visited, 19);
    let mut reachable = vec![proto_a, proto_b, dirty_leaf, weak_map, root, dirty_node];
    reachable.extend(leaves.iter().copied());
    reachable.extend(old_nodes.iter().copied());
    let mut all = reachable.clone();
    all.push(weak_val);
    for id in all {
        assert!(heap.marks.contains(id.raw()));
    }
    assert_ne!(
        heap.get_word(dirty_node.raw(), 3) & u64::from(FLAG_CLEAN),
        0
    );

    work.clear();
    work.full = true;
    add_roots(&mut heap, &mut work, &[Value::from_object(root)]);
    super::drain_full_in(&mut heap, &mut work);
    assert_eq!(work.visited, 18);
    for id in reachable {
        assert!(heap.marks.contains(id.raw()));
    }
}

#[cfg(not(feature = "gc_zeal"))]
#[test]
fn collect_uses_batched_full_mark_above_prefetch_threshold() {
    let mut heap = Heap::new();
    let mut hooks = NoopHostHooks;
    let count = 22_000;
    let proto = heap.alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = Some(proto);
    let mut nodes = Vec::with_capacity(count);
    for _ in 0..count {
        nodes.push(heap.alloc_object(SlabClass::Class4, header));
    }
    for i in 0..count {
        let left = 2 * i + 1;
        if left < count {
            assert!(heap.set_inline(nodes[i], 0, Value::from_object(nodes[left])));
        }
        let right = 2 * i + 2;
        if right < count {
            assert!(heap.set_inline(nodes[i], 1, Value::from_object(nodes[right])));
        }
    }
    for _ in 0..16 {
        heap.alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary));
    }
    assert!(heap.cells.len() >= super::MIN_PREFETCH_GRANULES);
    let stats = collect(&mut heap, &[Value::from_object(nodes[0])], &mut hooks);
    assert!(stats.full);
    assert_eq!(stats.objects_visited, count + 1);
    assert_eq!(stats.objects_freed, 16);
    assert!(heap.is_live(proto));
    assert!(heap.is_live(nodes[0]));
    assert!(heap.is_live(nodes[count - 1]));
    assert!(heap.miscounted().is_empty());
    let stats2 = collect(&mut heap, &[Value::from_object(nodes[0])], &mut hooks);
    assert_eq!(stats2.objects_visited, count + 1);
    assert_eq!(stats2.objects_freed, 0);
    assert!(heap.miscounted().is_empty());
}

#[cfg(target_arch = "x86_64")]
#[test]
fn prefetch_object_handles_end_of_cells_and_out_of_bounds_raw() {
    let mut heap = Heap::new();
    let id = heap.alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
    let len = heap.cells.len();
    let before = heap.cells.clone();
    for raw in [
        id.raw(),
        (len - 2) as u32,
        (len - 1) as u32,
        len as u32,
        u32::MAX,
    ] {
        super::prefetch_object(heap.cells.as_slice(), raw);
    }
    assert_eq!(heap.cells, before);
}

#[cfg(target_arch = "x86_64")]
struct FullGraph {
    heap: Heap,
    proto_b: ObjectId,
    weak_val: ObjectId,
    root: ObjectId,
    root_elems: crate::value::ElementsId,
}

#[cfg(target_arch = "x86_64")]
fn build_graph() -> FullGraph {
    let mut heap = Heap::with_seed(0);
    let (proto_b, weak_val, root, root_elems) = {
        let mut scope = RootScope::new(&mut heap);
        let proto_a = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(proto_a);
        let proto_b = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(proto_b);
        let weak_val = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(weak_val);
        let weak_map = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::WeakMap));
        scope.root_obj(weak_map);
        let weak_raw = scope.heap_mut().weak_maps.alloc_raw(WeakMapData::default());
        scope.heap_mut().set_payload(weak_map, u64::from(weak_raw));

        let mut node_header = ObjHeader::new(ObjectKind::Ordinary);
        node_header.proto = Some(proto_a);
        let mut nodes = Vec::with_capacity(48);
        for _ in 0..48 {
            let id = scope
                .heap_mut()
                .alloc_object(SlabClass::Class1, node_header);
            scope.root_obj(id);
            nodes.push(id);
        }
        for i in 0..48 {
            let left = 2 * i + 1;
            if left < 48 {
                assert!(
                    scope
                        .heap_mut()
                        .set_inline(nodes[i], 0, Value::from_object(nodes[left]),)
                );
            }
            let right = 2 * i + 2;
            if right < 48 {
                assert!(
                    scope
                        .heap_mut()
                        .set_inline(nodes[i], 1, Value::from_object(nodes[right]),)
                );
            }
        }
        let mut arrays = Vec::with_capacity(6);
        for i in 0..6 {
            let array = scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Array));
            scope.root_obj(array);
            let values = match i {
                0 => vec![Value::from_object(nodes[24]), Value::from_object(nodes[47])],
                1 => vec![
                    Value::from_object(nodes[30]),
                    Value::from_object(nodes[31]),
                    Value::from_object(nodes[32]),
                ],
                2 => vec![Value::from_object(weak_map), Value::UNDEFINED],
                3 => vec![Value::from_object(nodes[40]), Value::from_object(nodes[41])],
                _ => vec![Value::from_object(nodes[24 + i]), Value::UNDEFINED],
            };
            let elems = scope
                .heap_mut()
                .alloc_elements(ElementsKind::PackedValues(values));
            let mut header = scope.heap().header(array);
            header.elements = Some(elems);
            scope.heap_mut().set_header(array, &header);
            arrays.push(array);
        }
        let root = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Array));
        scope.root_obj(root);
        let mut values = vec![Value::from_object(nodes[0])];
        values.extend(arrays.iter().map(|&id| Value::from_object(id)));
        values.push(Value::from_object(weak_map));
        values.push(Value::UNDEFINED);
        let root_elems = scope
            .heap_mut()
            .alloc_elements(ElementsKind::PackedValues(values));
        let mut root_header = scope.heap().header(root);
        root_header.elements = Some(root_elems);
        scope.heap_mut().set_header(root, &root_header);
        for i in 0..8 {
            let header = ObjHeader::new(ObjectKind::Ordinary);
            if i % 2 == 0 {
                scope.heap_mut().alloc_object(SlabClass::Class0, header);
            } else {
                scope.heap_mut().alloc_object(SlabClass::Class1, header);
            }
        }
        (proto_b, weak_val, root, root_elems)
    };
    FullGraph {
        heap,
        proto_b,
        weak_val,
        root,
        root_elems,
    }
}

#[cfg(target_arch = "x86_64")]
fn add_dirty_nodes(
    heap: &mut Heap,
    root: ObjectId,
    root_elems: crate::value::ElementsId,
    proto_b: ObjectId,
) -> (ObjectId, ObjectId) {
    let mut scope = RootScope::new(heap);
    scope.root_obj(root);
    scope.root_obj(proto_b);
    let dirty_leaf = scope
        .heap_mut()
        .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
    scope.root_obj(dirty_leaf);
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = Some(proto_b);
    let second_dirty =
        scope
            .heap_mut()
            .alloc_pair_object(header, Value::UNDEFINED, Value::UNDEFINED);
    scope.root_obj(second_dirty);
    let dirty_node = scope.heap_mut().alloc_pair_object(
        header,
        Value::from_object(dirty_leaf),
        Value::from_object(second_dirty),
    );
    scope.root_obj(dirty_node);
    assert_eq!(
        scope.heap().get_word(dirty_node.raw(), 3) & u64::from(FLAG_CLEAN),
        0
    );
    assert!(
        scope
            .heap_mut()
            .elements
            .overwrite(root_elems, 8, Value::from_object(dirty_node))
            .is_some()
    );
    (dirty_node, dirty_leaf)
}

#[cfg(target_arch = "x86_64")]
#[test]
fn drain_fast_full_x86_matches_drain_fast_on_deep_and_wide_graph() {
    let mut graph_x86 = build_graph();
    let mut graph_ref = build_graph();
    let mut hooks = NoopHostHooks;
    collect(
        &mut graph_x86.heap,
        &[
            Value::from_object(graph_x86.root),
            Value::from_object(graph_x86.proto_b),
            Value::from_object(graph_x86.weak_val),
        ],
        &mut hooks,
    );
    collect(
        &mut graph_ref.heap,
        &[
            Value::from_object(graph_ref.root),
            Value::from_object(graph_ref.proto_b),
            Value::from_object(graph_ref.weak_val),
        ],
        &mut hooks,
    );
    let (dirty_node_x86, dirty_leaf_x86) = add_dirty_nodes(
        &mut graph_x86.heap,
        graph_x86.root,
        graph_x86.root_elems,
        graph_x86.proto_b,
    );
    let (_, dirty_leaf_ref) = add_dirty_nodes(
        &mut graph_ref.heap,
        graph_ref.root,
        graph_ref.root_elems,
        graph_ref.proto_b,
    );

    let mut work_x86 = Work::new();
    work_x86.full = true;
    add_roots(
        &mut graph_x86.heap,
        &mut work_x86,
        &[Value::from_object(graph_x86.root)],
    );
    work_x86.wait_for_key(
        Value::from_object(dirty_leaf_x86),
        Value::from_object(graph_x86.weak_val),
    );
    super::drain_full_in(&mut graph_x86.heap, &mut work_x86);

    let mut work_ref = Work::new();
    work_ref.full = true;
    add_roots(
        &mut graph_ref.heap,
        &mut work_ref,
        &[Value::from_object(graph_ref.root)],
    );
    work_ref.wait_for_key(
        Value::from_object(dirty_leaf_ref),
        Value::from_object(graph_ref.weak_val),
    );
    super::drain_loop::<true>(&mut graph_ref.heap, &mut work_ref);

    assert!(work_x86.gray.is_empty() && work_x86.values.is_empty());
    assert_eq!(work_x86.visited, work_ref.visited);
    assert_eq!(work_x86.weak_maps, work_ref.weak_maps);
    assert!(!work_x86.has_waiting() && !work_ref.has_waiting());
    assert_eq!(graph_x86.heap.became_old, graph_ref.heap.became_old);
    assert_eq!(graph_x86.heap.marks.words(), graph_ref.heap.marks.words());
    assert_ne!(
        graph_x86.heap.get_word(dirty_node_x86.raw(), 3) & u64::from(FLAG_CLEAN),
        0
    );
}
