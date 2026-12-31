// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::vec;
use alloc::vec::Vec;

use super::PAGE_EMPTY;
use super::super::{Heap, ObjHeader, ObjectKind, PAGE_GRANULES, PAGE_SHIFT, SlabClass};
use crate::host::NoopHostHooks;
use crate::value::{ObjectId, Value};

fn alloc_rooted(heap: &mut Heap, class: SlabClass) -> ObjectId {
    let id = heap.alloc_object(class, ObjHeader::new(ObjectKind::Ordinary));
    heap.roots.push(Value::from_object(id));
    id
}

fn full_collect(heap: &mut Heap) -> crate::gc::GcStats {
    let mut hooks = NoopHostHooks;
    let stats = crate::gc::collect(heap, &[], &mut hooks);
    heap.complete_sweep();
    stats
}

#[test]
fn empty_page_reused_by_other_class_before_table_grows() {
    let mut heap = Heap::new();
    let base = heap.roots.push_frame();
    let victim = alloc_rooted(&mut heap, SlabClass::Class4);
    let anchor = alloc_rooted(&mut heap, SlabClass::Class0);
    heap.roots.pop_frame(base);
    heap.roots.push(Value::from_object(anchor));
    full_collect(&mut heap);
    assert_eq!(heap.page_class.len(), 3);
    assert_eq!(heap.page_class[1], PAGE_EMPTY);
    assert!(!heap.is_live(victim));
    assert!(heap.is_live(anchor));
    let reused = alloc_rooted(&mut heap, SlabClass::Class2);
    assert!(heap.set_inline(reused, 3, Value::from_i32(42)));
    let second = alloc_rooted(&mut heap, SlabClass::Class2);
    assert_eq!(heap.page_class.len(), 3);
    assert_eq!(reused.raw() >> PAGE_SHIFT, 1);
    assert_eq!(second.raw(), reused.raw() + 4);
    assert_eq!(heap.page_class[1], SlabClass::Class2 as u8);
    assert_eq!(heap.get_inline(reused, 3), Some(Value::from_i32(42)));
    assert!(heap.miscounted().is_empty());
}

#[cfg(not(feature = "gc_zeal"))]
#[test]
fn lazy_sweep_hands_over_only_fully_swept_empty_page_and_frees_outside_buffers() {
    let mut heap = Heap::new();
    let victim0 = heap.alloc_object(SlabClass::Class4, ObjHeader::new(ObjectKind::Ordinary));
    assert!(heap.reserve_outside(victim0, 8).is_some());
    for _ in 1..170 {
        let id = heap.alloc_object(SlabClass::Class4, ObjHeader::new(ObjectKind::Ordinary));
        assert!(heap.reserve_outside(id, 8).is_some());
    }
    assert_eq!(heap.buffers.bytes, 170 * 64);
    let buf_class = heap.page_class[2];
    let kept_on_partial = alloc_rooted(&mut heap, SlabClass::Class4);
    for _ in 0..169 {
        heap.alloc_object(SlabClass::Class4, ObjHeader::new(ObjectKind::Ordinary));
    }
    for _ in 0..180_000 {
        heap.alloc_object(SlabClass::Class4, ObjHeader::new(ObjectKind::Ordinary));
    }
    let _anchor = alloc_rooted(&mut heap, SlabClass::Class0);
    let bumping_obj = alloc_rooted(&mut heap, SlabClass::Class1);
    let bumping_page = bumping_obj.raw() >> PAGE_SHIFT;
    let mut hooks = NoopHostHooks;
    crate::gc::collect_due(&mut heap, &[], &mut hooks);
    assert!(heap.unswept.is_some());
    assert_eq!(heap.page_class[1], SlabClass::Class4 as u8);
    assert_eq!(heap.buffers.bytes, 170 * 64);
    assert!(!heap.is_live(victim0));
    let pages_before = heap.page_class.len();
    let reused = alloc_rooted(&mut heap, SlabClass::Class3);
    assert_eq!(reused.raw() >> PAGE_SHIFT, 1);
    assert_eq!(heap.page_class.len(), pages_before);
    assert_eq!(heap.page_class[1], SlabClass::Class3 as u8);
    assert_eq!(heap.buffers.bytes, 0);
    assert_eq!(heap.page_class[3], SlabClass::Class4 as u8);
    assert!(heap.is_live(kept_on_partial));
    for _ in 0..4 {
        alloc_rooted(&mut heap, SlabClass::Class3);
    }
    for _ in 0..4 {
        alloc_rooted(&mut heap, SlabClass::Class1);
    }
    heap.sweep_pieces(500);
    assert!(heap.unswept.is_some());
    assert_eq!(heap.page_class[1], SlabClass::Class3 as u8);
    assert_eq!(heap.page_class[3], SlabClass::Class4 as u8);
    assert_eq!(
        heap.page_class[bumping_page as usize],
        SlabClass::Class1 as u8
    );
    heap.complete_sweep();
    assert!(heap.unswept.is_none());
    assert_eq!(heap.page_class[2], buf_class);
    assert_eq!(heap.page_class[3], SlabClass::Class4 as u8);
    assert_eq!(
        heap.page_class[bumping_page as usize],
        SlabClass::Class1 as u8
    );
    heap.check_buffer_owners();
    assert!(heap.miscounted().is_empty());
}

#[cfg(feature = "lazy_sweep_zeal")]
#[test]
fn lazy_sweep_zeal_sweeps_empty_unswept_page_and_frees_outside_buffers() {
    let mut heap = Heap::new();
    for _ in 0..170 {
        let id = alloc_rooted(&mut heap, SlabClass::Class4);
        assert!(heap.reserve_outside(id, 8).is_some());
    }
    assert_eq!(heap.buffers.bytes, 170 * 64);
    let buf_class = heap.page_class[2];
    let kept = alloc_rooted(&mut heap, SlabClass::Class4);
    let anchor = alloc_rooted(&mut heap, SlabClass::Class0);
    heap.roots.truncate(0);
    heap.roots.push(Value::from_object(kept));
    heap.roots.push(Value::from_object(anchor));
    let mut hooks = NoopHostHooks;
    crate::gc::collect_due(&mut heap, &[], &mut hooks);
    assert!(heap.unswept.is_some());
    assert_eq!(heap.page_class[1], SlabClass::Class4 as u8);
    assert!(heap.buffers.bytes > 0);
    let start = heap
        .take_empty_page_for_class(SlabClass::Class3)
        .expect("reused");
    assert_eq!(start, 1u32 << PAGE_SHIFT);
    assert_eq!(heap.buffers.bytes, 0);
    assert_eq!(heap.page_class[1], SlabClass::Class3 as u8);
    assert_eq!(heap.page_class[3], SlabClass::Class4 as u8);
    heap.complete_sweep();
    assert_eq!(heap.page_class[2], buf_class);
    heap.check_buffer_owners();
    assert!(heap.miscounted().is_empty());
}

#[test]
fn outside_buffers_takes_empty_page_and_keeps_it_for_later_buffers() {
    let mut heap = Heap::new();
    let base = heap.roots.push_frame();
    let victim = alloc_rooted(&mut heap, SlabClass::Class4);
    let anchor = alloc_rooted(&mut heap, SlabClass::Class0);
    heap.roots.pop_frame(base);
    heap.roots.push(Value::from_object(anchor));
    full_collect(&mut heap);
    assert_eq!(heap.page_class[1], PAGE_EMPTY);
    assert_eq!(heap.page_class.len(), 3);
    assert!(!heap.is_live(victim));
    let first = heap.reserve_outside(anchor, 512).expect("buffer");
    assert_eq!(heap.page_class.len(), 3);
    assert_eq!((first.raw() >> 4) >> PAGE_SHIFT, 1);
    let buf_class = heap.page_class[1];
    assert!(SlabClass::from_u8(buf_class).is_none());
    assert_ne!(buf_class, PAGE_EMPTY);
    assert!(heap.set_outside_value(anchor, 0, Value::from_i32(7)));
    assert!(heap.set_outside_value(anchor, 511, Value::from_i32(9)));
    assert_eq!(heap.outside_value(anchor, 0), Some(Value::from_i32(7)));
    assert_eq!(heap.outside_value(anchor, 511), Some(Value::from_i32(9)));
    heap.check_buffer_owners();
    assert!(heap.miscounted().is_empty());
    heap.free_overflow(first);
    let mut header = heap.header(anchor);
    header.aux = 0;
    heap.set_header(anchor, &header);
    full_collect(&mut heap);
    assert_eq!(heap.page_class.len(), 3);
    assert_eq!(heap.page_class[1], buf_class);
    assert!(heap.miscounted().is_empty());
    let second = heap.reserve_outside(anchor, 16).expect("reused");
    assert_eq!(heap.page_class.len(), 3);
    assert_eq!((second.raw() >> 4) >> PAGE_SHIFT, 1);
    assert!(heap.set_outside_value(anchor, 15, Value::from_i32(11)));
    assert_eq!(heap.outside_value(anchor, 15), Some(Value::from_i32(11)));
    heap.check_buffer_owners();
    assert!(heap.miscounted().is_empty());
}

#[test]
fn empty_page_changes_size_class_twice_without_growing_table() {
    let mut heap = Heap::new();
    let base = heap.roots.push_frame();
    let victim = alloc_rooted(&mut heap, SlabClass::Class4);
    let anchor = alloc_rooted(&mut heap, SlabClass::Class0);
    heap.roots.pop_frame(base);
    heap.roots.push(Value::from_object(anchor));
    full_collect(&mut heap);
    assert_eq!(heap.page_class[1], PAGE_EMPTY);
    assert_eq!(heap.page_class.len(), 3);
    assert!(!heap.is_live(victim));
    let v2 = alloc_rooted(&mut heap, SlabClass::Class1);
    assert_eq!(v2.raw() >> PAGE_SHIFT, 1);
    assert_eq!(heap.page_class.len(), 3);
    assert!(heap.set_inline(v2, 0, Value::from_i32(21)));
    assert!(heap.set_inline(v2, 1, Value::from_i32(22)));
    heap.roots.truncate(1);
    full_collect(&mut heap);
    assert_eq!(heap.page_class[1], PAGE_EMPTY);
    assert!(!heap.is_live(v2));
    let v3 = alloc_rooted(&mut heap, SlabClass::Class3);
    assert!(heap.set_inline(v3, 5, Value::from_i32(31)));
    let v4 = alloc_rooted(&mut heap, SlabClass::Class3);
    assert!(heap.set_inline(v4, 5, Value::from_i32(32)));
    assert_eq!(v3.raw() >> PAGE_SHIFT, 1);
    assert_eq!(v4.raw(), v3.raw() + 5);
    assert_eq!(heap.page_class.len(), 3);
    full_collect(&mut heap);
    assert!(heap.is_live(anchor));
    assert!(heap.is_live(v3));
    assert!(heap.is_live(v4));
    assert_eq!(heap.get_inline(v3, 5), Some(Value::from_i32(31)));
    assert_eq!(heap.get_inline(v4, 5), Some(Value::from_i32(32)));
    assert!(heap.miscounted().is_empty());
}

#[test]
fn is_live_and_cell_walk_right_after_size_change_before_first_new_cell() {
    let mut heap = Heap::new();
    let mut old_ids = Vec::new();
    for i in 0..20 {
        let id = alloc_rooted(&mut heap, SlabClass::Class2);
        assert!(heap.set_inline(id, 0, Value::from_i32(i + 1)));
        old_ids.push(id);
    }
    let anchor = alloc_rooted(&mut heap, SlabClass::Class0);
    heap.roots.truncate(0);
    heap.roots.push(Value::from_object(anchor));
    full_collect(&mut heap);
    assert_eq!(heap.page_class[1], PAGE_EMPTY);
    for &id in &old_ids {
        assert!(!heap.is_live(id));
    }
    let start = heap
        .take_empty_page_for_class(SlabClass::Class1)
        .expect("reused");
    assert_eq!(start, 1u32 << PAGE_SHIFT);
    assert_eq!(heap.page_class[1], SlabClass::Class1 as u8);
    let misaligned = old_ids[1];
    assert_eq!(heap.class_of_granule(misaligned.raw()), None);
    let aligned = old_ids[3];
    assert_eq!(
        heap.class_of_granule(aligned.raw()),
        Some(SlabClass::Class1)
    );
    assert_eq!(heap.kind_of(aligned), ObjectKind::Free);
    let mut live = Vec::new();
    for (page, &byte) in heap.page_class.iter().enumerate() {
        let Some(class) = SlabClass::from_u8(byte) else {
            continue;
        };
        let stride = class.granules_per_cell();
        let base = (page as u32) << PAGE_SHIFT;
        for slot in 0..PAGE_GRANULES / stride {
            let Some(id) = ObjectId::from_raw(base + slot * stride) else {
                continue;
            };
            if heap.is_live(id) {
                live.push(id);
            }
        }
    }
    assert_eq!(live, vec![anchor]);
    let class1_slots = PAGE_GRANULES / SlabClass::Class1.granules_per_cell();
    assert_eq!(class1_slots, 341);
    for slot in 0..class1_slots {
        let raw = (1u32 << PAGE_SHIFT) + slot * SlabClass::Class1.granules_per_cell();
        let id = ObjectId::from_raw(raw).expect("slot");
        assert_eq!(heap.kind_of(id), ObjectKind::Free);
        assert!(!heap.is_live(id));
    }
    let stats = full_collect(&mut heap);
    assert_eq!(stats.objects_freed, 0);
    assert_eq!(heap.page_class[1], PAGE_EMPTY);
    assert!(heap.is_live(anchor));
    assert!(heap.miscounted().is_empty());
}
