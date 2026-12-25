// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::gc::young_tests::{engine, run};
use crate::DefaultHost;
use crate::gc::{RootScope, collect, collect_young};
use crate::heap::data::{GEN_FLAG_INLINE_THIS, GenExtra};
use crate::heap::{
    ClosureData, ElementsKind, FLAG_EXTENSIBLE, FLAG_SHARED_ELEMENTS, GeneratorData, Phase,
    PromiseData, SlabClass, UpvalueCell, WeakMapData,
};
use crate::host::NoopHostHooks;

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
                .elements
                .push_one(empty_elems, Value::from_object(child_push)),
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
        let u0 = scope.heap_mut().alloc_upvalue(UpvalueCell {
            value: Value::from_object(u_obj0),
            open: false,
        });
        let u1 = scope.heap_mut().alloc_upvalue(UpvalueCell {
            value: Value::from_object(u_obj1),
            open: false,
        });
        let u2 = scope.heap_mut().alloc_upvalue(UpvalueCell {
            value: Value::from_object(u_obj2),
            open: false,
        });
        let u3 = scope.heap_mut().alloc_upvalue(UpvalueCell {
            value: Value::from_string(u_str),
            open: false,
        });
        let closure_index = scope.heap_mut().alloc_closure(ClosureData {
            env: Some(env_obj),
            upvalues: vec![u0, u1, u2, u3],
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
fn plain_generator_fast_mark_keeps_saved_values_upvalues_and_microtasks() {
    let mut heap = Heap::new();
    let mut hooks = NoopHostHooks;
    let (gen1, gen2, closure, saved_obj, saved_str, upval_obj, inline_obj) = {
        let mut scope = RootScope::new(&mut heap);
        let closure = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(closure);
        let saved_obj = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(saved_obj);
        let saved_str = scope.heap_mut().alloc_latin1(b"generator-saved");
        scope.root_val(Value::from_string(saved_str));
        let upval_obj = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(upval_obj);
        let gen1 = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Generator));
        scope.root_obj(gen1);
        let upval = scope.heap_mut().alloc_upvalue(UpvalueCell {
            value: Value::from_object(upval_obj),
            open: false,
        });
        let index = scope.heap_mut().generators.alloc_raw(GeneratorData {
            closure: Some(closure),
            saved: vec![Value::from_object(saved_obj), Value::from_string(saved_str)],
            extra: Some(Box::new(GenExtra {
                saved_upvalues: vec![(0, upval)],
                ..GenExtra::default()
            })),
            ..GeneratorData::default()
        });
        scope.heap_mut().set_payload(gen1, u64::from(index));
        let inline_obj = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(inline_obj);
        let gen2 = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Generator));
        scope.root_obj(gen2);
        let index2 = scope.heap_mut().generators.alloc_raw(GeneratorData {
            flags: GEN_FLAG_INLINE_THIS,
            pc: inline_obj.raw(),
            ..GeneratorData::default()
        });
        scope.heap_mut().set_payload(gen2, u64::from(index2));
        (
            gen1, gen2, closure, saved_obj, saved_str, upval_obj, inline_obj,
        )
    };
    let roots = [Value::from_object(gen1), Value::from_object(gen2)];
    for _ in 0..2 {
        collect_young(&mut heap, &roots, &mut hooks);
        collect(&mut heap, &roots, &mut hooks);
        assert!(heap.is_live(gen1) && heap.is_live(gen2));
        assert!(heap.is_live(closure) && heap.is_live(saved_obj));
        assert!(heap.strings.get(saved_str).is_some());
        assert!(heap.is_live(upval_obj) && heap.is_live(inline_obj));
        assert_eq!(heap.miscounted(), []);
    }
    collect(&mut heap, &[], &mut hooks);
    assert!(!heap.is_live(gen1) && !heap.is_live(gen2));
    assert!(!heap.is_live(closure) && !heap.is_live(saved_obj));
    assert!(heap.strings.get(saved_str).is_none());
    assert!(!heap.is_live(upval_obj) && !heap.is_live(inline_obj));
    assert_eq!(heap.miscounted(), []);
}

#[test]
fn inline_async_for_await_generators_survive_collections() {
    let mut engine = engine();
    let source = r#"
var __out = 'pending';
var __resolveGate;
const gate = new Promise(r => { __resolveGate = r; });
function launch() {
  const tasks = [];
  for (let i = 0; i < 16; i++) {
    const make = (n) => {
      const obj = { tag: 'obj-' + n };
      const text = 's-' + n + '-' + 'x'.repeat(40);
      let captured = n;
      return (async () => {
        const local = { obj, text, get: () => captured };
        const v = await gate;
        return local.obj.tag + ':' + local.text.length + ':' + local.get() + ':' + v;
      })();
    };
    tasks.push(make(i));
  }
  Promise.all(tasks).then(v => { __out = v.join(','); });
}
launch();
0
"#;
    assert_eq!(run(&mut engine, source), "0");
    for _ in 0..2 {
        engine.realm_mut().vm.collect_young(&mut DefaultHost);
        assert!(engine.realm().vm.heap.miscounted().is_empty());
        engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
        assert!(engine.realm().vm.heap.miscounted().is_empty());
        assert!(engine.realm().vm.heap.generators.accounting_exact());
    }
    assert_eq!(run(&mut engine, "__resolveGate(7); 0"), "0");
    let expected = (0..16)
        .map(|i| format!("obj-{i}:{}:{i}:7", format!("s-{i}-").len() + 40))
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(run(&mut engine, "__out"), expected);
}
