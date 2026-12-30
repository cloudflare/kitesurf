// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::{format, vec};
use alloc::string::String;
use alloc::vec::Vec;

use super::*;

#[test]
fn cell_starts_agree_with_the_layout_of_a_page() {
    for raw in 0..SLAB_CLASSES as u8 {
        let class = SlabClass::from_u8(raw).expect("class");
        let stride = class.granules_per_cell();
        for granule in 0..PAGE_GRANULES {
            let word = CELL_STARTS[class.index()][granule as usize / 64];
            let starts = granule % stride == 0 && granule + stride <= PAGE_GRANULES;
            assert_eq!(
                (word >> (granule % 64)) & 1 != 0,
                starts,
                "{class:?} {granule}"
            );
        }
    }
}

#[test]
fn class3_page_packing_traces_sixth_slot_and_reuses_swept_cells() {
    let mut heap = Heap::new();
    let mut kept = Vec::new();
    for i in 0..110 {
        let id = heap.alloc_object(SlabClass::Class3, ObjHeader::new(ObjectKind::Ordinary));
        heap.roots.push(Value::from_object(id));
        let tag = heap.alloc_latin1(format!("s{i}").as_bytes());
        assert!(heap.set_inline(id, 5, Value::from_string(tag)));
        assert_eq!(heap.inline_cap(id), 6);
        kept.push((id, tag));
    }
    let drop_frame = heap.roots.push_frame();
    let mut dropped = Vec::new();
    for _ in 0..110 {
        let id = heap.alloc_object(SlabClass::Class3, ObjHeader::new(ObjectKind::Ordinary));
        heap.roots.push(Value::from_object(id));
        dropped.push(id);
    }
    let class3 = SlabClass::Class3 as u8;
    assert_eq!(heap.page_class.iter().filter(|&&c| c == class3).count(), 2);
    let pages_before = heap.page_class.len();
    let anchor = heap.alloc_object(SlabClass::Class3, ObjHeader::new(ObjectKind::Ordinary));
    heap.roots.pop_frame(drop_frame);
    heap.roots.push(Value::from_object(anchor));
    let mut hooks = crate::host::NoopHostHooks;
    let stats = crate::gc::collect(&mut heap, &[], &mut hooks);
    heap.complete_sweep();
    if !cfg!(feature = "lazy_sweep_zeal") {
        assert_eq!(stats.objects_freed, 110);
    }
    assert_eq!(heap.object_count(), 111);
    for (i, &(id, tag)) in kept.iter().enumerate() {
        assert!(heap.is_live(id));
        assert_eq!(heap.get_inline(id, 5), Some(Value::from_string(tag)));
        assert!(heap.strings.eq_str(tag, &format!("s{i}")));
    }
    for &id in &dropped {
        assert!(!heap.is_live(id));
        assert_eq!(heap.kind_of(id), ObjectKind::Free);
        assert_eq!(heap.inline_cap(id), 6);
    }
    let reuse_frame = heap.roots.push_frame();
    for _ in 0..110 {
        let id = heap.alloc_object(SlabClass::Class3, ObjHeader::new(ObjectKind::Ordinary));
        heap.roots.push(Value::from_object(id));
    }
    assert_eq!(heap.page_class.len(), pages_before);
    assert!(heap.miscounted().is_empty());
    heap.roots.pop_frame(reuse_frame);
}

#[test]
fn sweep_page_fast_paths_handle_plain_closure_array_and_complex_cells() {
    let mut heap = Heap::new();
    let mut hooks = crate::host::NoopHostHooks;
    let (
        kept,
        dead_plain,
        dead_closure,
        closure_raw,
        dead_array,
        arr_elems,
        dead_complex,
        complex_elems,
    ) = {
        let mut scope = crate::gc::RootScope::new(&mut heap);
        let kept = scope
            .heap_mut()
            .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(kept);
        let dead_plain = scope
            .heap_mut()
            .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(dead_plain);
        let dead_closure = scope
            .heap_mut()
            .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Closure));
        scope.root_obj(dead_closure);
        let closure_raw = scope
            .heap_mut()
            .alloc_closure(crate::heap::ClosureData::default());
        scope
            .heap_mut()
            .set_payload(dead_closure, u64::from(closure_raw));
        let dead_array = scope
            .heap_mut()
            .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Array));
        scope.root_obj(dead_array);
        let arr_elems = scope
            .heap_mut()
            .alloc_elements(crate::heap::ElementsKind::PackedI32(vec![1, 2, 3]));
        let mut arr_header = scope.heap().header(dead_array);
        arr_header.elements = Some(arr_elems);
        scope.heap_mut().set_header(dead_array, &arr_header);
        let dead_complex = scope
            .heap_mut()
            .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(dead_complex);
        let complex_elems = scope
            .heap_mut()
            .alloc_elements(crate::heap::ElementsKind::PackedI32(vec![4, 5]));
        let mut complex_header = scope.heap().header(dead_complex);
        complex_header.elements = Some(complex_elems);
        scope.heap_mut().set_header(dead_complex, &complex_header);
        (
            kept,
            dead_plain,
            dead_closure,
            closure_raw,
            dead_array,
            arr_elems,
            dead_complex,
            complex_elems,
        )
    };
    let roots = [crate::value::Value::from_object(kept)];
    let stats = crate::gc::collect(&mut heap, &roots, &mut hooks);
    assert_eq!(stats.objects_freed, 4);
    assert_eq!(stats.closures_freed, 1);
    assert!(heap.is_live(kept));
    for dead in [dead_plain, dead_closure, dead_array, dead_complex] {
        assert!(!heap.is_live(dead));
        assert_eq!(heap.kind_of(dead), ObjectKind::Free);
        assert_eq!(heap.inline_cap(dead), SlabClass::Class1.inline_slots());
    }
    if cfg!(feature = "gc_zeal") {
        assert_eq!(
            heap.get_inline(dead_plain, 0),
            Some(crate::value::Value::DEAD_POISON)
        );
    }
    assert!(heap.elements.get(arr_elems).is_none());
    assert!(heap.elements.get(complex_elems).is_none());
    assert!(heap.closures.get_raw(closure_raw).is_none());
    assert_eq!(heap.miscounted(), []);
    let second = crate::gc::collect(&mut heap, &roots, &mut hooks);
    assert_eq!(second.objects_freed, 0);
    assert!(heap.is_live(kept));
}

#[test]
fn sweep_page_fast_path_frees_dead_inline_and_spilled_promises() {
    let mut heap = Heap::new();
    let mut hooks = crate::host::NoopHostHooks;
    let (kept, dead_pending, dead_fulfilled, dead_spilled, prom_raw) = {
        let mut scope = crate::gc::RootScope::new(&mut heap);
        let kept = scope.heap_mut().alloc_object(
            SlabClass::Class0,
            ObjHeader {
                aux_u32: super::super::promise::PROMISE_INLINE_FULFILLED,
                ..ObjHeader::new(ObjectKind::Promise)
            },
        );
        scope.root_obj(kept);
        let dead_pending = scope.heap_mut().alloc_object(
            SlabClass::Class0,
            ObjHeader {
                aux_u32: super::super::promise::PROMISE_INLINE_PENDING,
                ..ObjHeader::new(ObjectKind::Promise)
            },
        );
        scope.root_obj(dead_pending);
        let dead_fulfilled = scope.heap_mut().alloc_object(
            SlabClass::Class0,
            ObjHeader {
                aux_u32: super::super::promise::PROMISE_INLINE_FULFILLED,
                payload: Value::from_i32(7).to_bits(),
                ..ObjHeader::new(ObjectKind::Promise)
            },
        );
        scope.root_obj(dead_fulfilled);
        let prom_raw = scope
            .heap_mut()
            .promises
            .alloc_raw(crate::heap::PromiseData::default());
        let dead_spilled = scope.heap_mut().alloc_object(
            SlabClass::Class0,
            ObjHeader {
                payload: u64::from(prom_raw),
                ..ObjHeader::new(ObjectKind::Promise)
            },
        );
        scope.root_obj(dead_spilled);
        (kept, dead_pending, dead_fulfilled, dead_spilled, prom_raw)
    };
    let roots = [crate::value::Value::from_object(kept)];
    let stats = crate::gc::collect(&mut heap, &roots, &mut hooks);
    assert_eq!(stats.objects_freed, 3);
    assert!(heap.is_live(kept));
    for dead in [dead_pending, dead_fulfilled, dead_spilled] {
        assert!(!heap.is_live(dead));
        assert_eq!(heap.kind_of(dead), ObjectKind::Free);
    }
    assert!(heap.promises.get_raw(prom_raw).is_none());
    assert!(heap.miscounted().is_empty());
}

#[test]
fn write_helpers_for_fresh_objects_leave_the_clean_mark_clear() {
    let mut heap = Heap::new();
    let id = heap.alloc_object(SlabClass::Class2, ObjHeader::new(ObjectKind::Ordinary));
    assert_eq!(heap.header(id).inline_cap, 4);
    assert_eq!(heap.get_word(id.raw(), 3) & u64::from(FLAG_CLEAN), 0);
    heap.set_inline_fresh(id, 2, Value::from_i32(99));
    heap.set_shape_admitted(id, ShapeId::DENSE_ARRAY);
    assert_eq!(heap.inline_value(id, 2), Value::from_i32(99));
    assert_eq!(heap.shape_of(id), ShapeId::DENSE_ARRAY);
    heap.set_payload_fresh(id, 0x0003_0000_0000_0007);
    assert_eq!(heap.header(id).payload, 0x0003_0000_0000_0007);
}

#[test]
fn checked_next_page_end_enforces_max_granules_bounds() {
    let page = PAGE_GRANULES as usize;
    let max = crate::heap::MAX_GRANULES;
    assert!(max.is_multiple_of(page));
    assert_eq!(checked_next_page_end(page, max), 2 * page);
    assert_eq!(checked_next_page_end(max - page, max), max);
    let panic = std::panic::catch_unwind(|| checked_next_page_end(max - page + 1, max));
    assert!(panic.is_err());
    let panic = std::panic::catch_unwind(|| checked_next_page_end(max, max));
    assert!(panic.is_err());
    let panic = std::panic::catch_unwind(|| checked_next_page_end(usize::MAX, max));
    assert!(panic.is_err());
}

#[test]
fn take_from_next_page_rejects_growth_past_max_granules_and_still_reuses_empty_pages() {
    struct MaxGranulesGuard(usize);
    impl MaxGranulesGuard {
        fn new(limit: usize) -> Self {
            let previous = crate::heap::TEST_MAX_GRANULES.with(|cell| cell.replace(limit));
            Self(previous)
        }
    }
    impl Drop for MaxGranulesGuard {
        fn drop(&mut self) {
            crate::heap::TEST_MAX_GRANULES.with(|cell| cell.set(self.0));
        }
    }

    let page = PAGE_GRANULES as usize;
    let cap = 2 * page;
    let _guard = MaxGranulesGuard::new(cap);
    let mut heap = Heap::new();
    assert_eq!(heap.cells.len(), page);
    let first = heap.alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
    let frame = heap.roots.push_frame();
    heap.roots.push(Value::from_object(first));
    assert_eq!(heap.cells.len(), cap);
    assert_eq!(heap.page_class.len(), 2);

    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        heap.alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary))
    }));
    let panic = panic.expect_err("growth past the cap must panic");
    let message = panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or_default();
    assert!(
        message.contains("the heap is too large for another page"),
        "unexpected panic message: {message}"
    );
    assert_eq!(heap.cells.len(), cap);
    assert_eq!(heap.page_class.len(), 2);
    assert!(heap.is_live(first));

    heap.roots.pop_frame(frame);
    crate::gc::collect(&mut heap, &[], &mut crate::host::NoopHostHooks);
    heap.complete_sweep();

    let reused = heap.alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary));
    assert_eq!(heap.cells.len(), cap);
    assert!(heap.is_live(reused));
}
