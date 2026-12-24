// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::gc::young_tests::{engine, run};
use crate::gc::{RootScope, collect, collect_young};
use crate::heap::{ClosureData, ElementsKind, Phase, PromiseData, SlabClass, UpvalueCell, WeakMapData};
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
}

#[test]
fn elements_has_values_tracks_numeric_skip_and_promotion_paths() {
    let mut heap = Heap::new();
    let mut hooks = NoopHostHooks;
    let (num_arr, num_elems, empty_arr, empty_elems, sparse_arr, sparse_elems) = {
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
        (
            num_arr,
            num_elems,
            empty_arr,
            empty_elems,
            sparse_arr,
            sparse_elems,
        )
    };
    let roots = [
        Value::from_object(num_arr),
        Value::from_object(empty_arr),
        Value::from_object(sparse_arr),
    ];
    collect(&mut heap, &roots, &mut hooks);
    let (child_set, child_push, child_sparse) = {
        let mut scope = RootScope::new(&mut heap);
        scope.root_obj(num_arr);
        scope.root_obj(empty_arr);
        scope.root_obj(sparse_arr);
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
            Some(1)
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
            chunk: None,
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
}
