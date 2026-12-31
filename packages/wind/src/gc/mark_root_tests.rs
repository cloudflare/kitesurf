// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::bigint::BigInt;

#[test]
fn root_slot_is_live_accepts_live_values_and_rejects_freed_slots() {
    let mut heap = Heap::new();
    let mut hooks = NoopHostHooks;
    let (obj, text, sym, big) = {
        let mut scope = RootScope::new(&mut heap);
        let obj = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(obj);
        let text = scope.heap_mut().alloc_latin1(b"live-root-string");
        scope.root_val(Value::from_string(text));
        let sym = scope.heap_mut().alloc_symbol(Some(text), false);
        scope.root_val(Value::from_symbol(sym));
        let big = scope.heap_mut().alloc_bigint(BigInt::from(7));
        scope.root_val(Value::from_bigint(big));
        (obj, text, sym, big)
    };
    let live_roots = [
        Value::from_object(obj),
        Value::from_string(text),
        Value::from_symbol(sym),
        Value::from_bigint(big),
    ];
    collect(&mut heap, &live_roots, &mut hooks);
    heap.complete_sweep();
    for value in live_roots {
        assert!(root_slot_is_live(&heap, value));
    }
    assert!(root_slot_is_live(&heap, Value::UNDEFINED));
    assert!(root_slot_is_live(&heap, Value::from_i32(7)));
    assert!(root_slot_is_live(
        &heap,
        Value::from_string(StringId::EMPTY)
    ));
    assert!(root_slot_is_live(&heap, Value::from_symbol(SymbolId(0))));

    collect(&mut heap, &[], &mut hooks);
    heap.complete_sweep();
    for value in live_roots {
        assert!(!root_slot_is_live(&heap, value));
    }
}

#[test]
fn root_slot_is_live_rejects_unaligned_granule_after_page_class_reuse() {
    let mut heap = Heap::new();
    let mut hooks = NoopHostHooks;
    let (first, second, anchor) = {
        let mut scope = RootScope::new(&mut heap);
        let first = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(first);
        let second = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(second);
        let anchor = scope
            .heap_mut()
            .alloc_object(SlabClass::Class4, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(anchor);
        (first, second, anchor)
    };
    collect(&mut heap, &[Value::from_object(anchor)], &mut hooks);
    heap.complete_sweep();
    assert!(!heap.is_live(first) && !heap.is_live(second));

    let reused = {
        let mut scope = RootScope::new(&mut heap);
        scope.root_obj(anchor);
        let reused = scope
            .heap_mut()
            .alloc_object(SlabClass::Class2, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(reused);
        for slot in 0..4 {
            assert!(
                scope
                    .heap_mut()
                    .set_inline(reused, slot, Value::from_i32(65536))
            );
        }
        reused
    };
    assert_eq!(reused.raw(), first.raw());
    assert_eq!(second.raw(), reused.raw() + 2);
    assert!(!root_slot_is_live(&heap, Value::from_object(second)));
    assert!(root_slot_is_live(&heap, Value::from_object(reused)));

    collect(
        &mut heap,
        &[Value::from_object(anchor), Value::from_object(reused)],
        &mut hooks,
    );
    heap.complete_sweep();
    for slot in 0..4 {
        assert_eq!(heap.get_inline(reused, slot), Some(Value::from_i32(65536)));
    }
    assert_eq!(heap.miscounted(), []);
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "unallocated")]
fn add_roots_debug_asserts_on_freed_object_root() {
    let mut heap = Heap::new();
    let mut hooks = NoopHostHooks;
    let freed = heap.alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
    collect(&mut heap, &[], &mut hooks);
    heap.complete_sweep();
    let mut work = Work::new();
    work.full = true;
    add_roots(&mut heap, &mut work, &[Value::from_object(freed)]);
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "unallocated")]
fn add_roots_debug_asserts_on_freed_string_root() {
    let mut heap = Heap::new();
    let mut hooks = NoopHostHooks;
    let freed = heap.alloc_latin1(b"freed-root-string");
    collect(&mut heap, &[], &mut hooks);
    heap.complete_sweep();
    let mut work = Work::new();
    work.full = true;
    add_roots(&mut heap, &mut work, &[Value::from_string(freed)]);
}

#[cfg(all(debug_assertions, not(feature = "gc_zeal")))]
#[test]
#[should_panic]
fn add_roots_debug_asserts_when_sweep_is_incomplete() {
    let mut heap = Heap::new();
    let mut hooks = NoopHostHooks;
    let kept = heap.alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
    heap.roots.push(Value::from_object(kept));
    for _ in 0..40_000 {
        heap.alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
    }
    crate::gc::collect_due(&mut heap, &[], &mut hooks);
    assert!(heap.unswept.is_some());
    let mut work = Work::new();
    work.full = true;
    add_roots(&mut heap, &mut work, &[]);
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "unaligned")]
fn drain_debug_asserts_on_unaligned_non_root_object_edge() {
    let mut heap = Heap::new();
    let mut hooks = NoopHostHooks;
    let (first, second, holder, anchor) = {
        let mut scope = RootScope::new(&mut heap);
        let first = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(first);
        let second = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(second);
        let holder = scope
            .heap_mut()
            .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(holder);
        let anchor = scope
            .heap_mut()
            .alloc_object(SlabClass::Class4, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(anchor);
        (first, second, holder, anchor)
    };
    collect(
        &mut heap,
        &[Value::from_object(holder), Value::from_object(anchor)],
        &mut hooks,
    );
    heap.complete_sweep();
    assert!(!heap.is_live(first) && !heap.is_live(second));

    let reused = {
        let mut scope = RootScope::new(&mut heap);
        scope.root_obj(holder);
        scope.root_obj(anchor);
        let reused = scope
            .heap_mut()
            .alloc_object(SlabClass::Class2, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(reused);
        for slot in 0..4 {
            assert!(
                scope
                    .heap_mut()
                    .set_inline(reused, slot, Value::from_i32(65536))
            );
        }
        reused
    };
    assert_eq!(reused.raw(), first.raw());
    assert_eq!(second.raw(), reused.raw() + 2);
    assert!(heap.set_inline(holder, 0, Value::from_object(second)));
    heap.complete_sweep();

    let mut work = Work::new();
    work.full = true;
    add_roots(
        &mut heap,
        &mut work,
        &[
            Value::from_object(holder),
            Value::from_object(anchor),
            Value::from_object(reused),
        ],
    );
    drain(&mut heap, &mut work);
}
