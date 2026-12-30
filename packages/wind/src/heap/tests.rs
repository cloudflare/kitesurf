// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Unit tests for slab allocation, element promotion, and heap arenas.

use super::*;
use alloc::vec;
use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::atom::Atom;
use crate::gc::RootScope;
use crate::host::HostHandle;
use crate::shape::DictObject;
use crate::value::{ShapeId, StringId, SymbolId, Value};

fn class0_header() -> ObjHeader {
    ObjHeader::new(ObjectKind::Ordinary)
}

#[test]
fn slab_classes_sizes_and_inline_caps_match_the_contract() {
    let expected = [
        (SlabClass::Class0, 2, 32, 0),
        (SlabClass::Class1, 3, 48, 2),
        (SlabClass::Class2, 4, 64, 4),
        (SlabClass::Class3, 5, 80, 6),
        (SlabClass::Class4, 6, 96, 8),
    ];
    for (class, granules, bytes, slots) in expected {
        assert_eq!(class.granules_per_cell(), granules);
        assert_eq!(class.cell_bytes(), bytes);
        assert_eq!(class.inline_slots(), slots);
        assert_eq!(SlabClass::from_u8(class as u8), Some(class));
    }
    assert_eq!(SlabClass::for_prop_count(0), SlabClass::Class0);
    assert_eq!(SlabClass::for_prop_count(2), SlabClass::Class1);
    assert_eq!(SlabClass::for_prop_count(3), SlabClass::Class2);
    assert_eq!(SlabClass::for_prop_count(5), SlabClass::Class3);
    assert_eq!(SlabClass::for_prop_count(6), SlabClass::Class3);
    assert_eq!(SlabClass::for_prop_count(7), SlabClass::Class4);
    assert_eq!(SlabClass::for_prop_count(8), SlabClass::Class4);
    assert_eq!(SlabClass::for_prop_count(64), SlabClass::Class4);
    assert_eq!(SlabClass::from_u8(5), None);
    assert_eq!(SlabClass::from_u8(9), None);
}

#[test]
fn header_roundtrips_through_granule_words() {
    let mut heap = Heap::new();
    let proto = {
        let mut scope = RootScope::new(&mut heap);
        let raw = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, class0_header());
        scope.root_obj(raw)
    };
    let header = ObjHeader {
        shape: heap
            .shapes
            .transition(ShapeId::EMPTY, Atom(4), Default::default()),
        proto: Some(proto),
        elements: Some(heap.alloc_elements(ElementsKind::PackedI32(vec![1, 2]))),
        aux: 7,
        payload: 0x1122_3344_5566_7788,
        flags: FLAG_EXTENSIBLE | FLAG_CALLABLE,
        kind: ObjectKind::Host,
        inline_cap: 0,
        aux_u32: 9,
    };
    let id = {
        let mut scope = RootScope::new(&mut heap);
        let raw = scope.heap_mut().alloc_object(SlabClass::Class0, header);
        scope.root_obj(raw)
    };
    let decoded = heap.header(id);
    assert_eq!(decoded.shape, header.shape);
    assert_eq!(decoded.proto, Some(proto));
    assert_eq!(decoded.elements, header.elements);
    assert_eq!(decoded.aux, 7);
    assert_eq!(decoded.payload, 0x1122_3344_5566_7788);
    assert_eq!(decoded.kind, ObjectKind::Host);
    assert_eq!(decoded.flags, FLAG_EXTENSIBLE | FLAG_CALLABLE);
    assert_eq!(decoded.aux_u32, 9);
    assert_eq!(decoded.host_handle(), HostHandle::new(0x5566_7788));
    assert_eq!(heap.kind_of(id), ObjectKind::Host);
    assert_eq!(heap.shape_of(id), header.shape);
    assert_eq!(heap.proto_of(id), Some(proto));
}

#[test]
fn all_four_classes_allocate_fixed_stride_cells() {
    let mut heap = Heap::new();
    let mut scope = RootScope::new(&mut heap);
    let classes = [
        (SlabClass::Class0, 0u8),
        (SlabClass::Class1, 2),
        (SlabClass::Class2, 4),
        (SlabClass::Class3, 6),
        (SlabClass::Class4, 8),
    ];
    let mut ids = Vec::new();
    for (class, slots) in classes {
        let raw = scope
            .heap_mut()
            .alloc_object(class, ObjHeader::new(ObjectKind::Ordinary));
        let id = scope.root_obj(raw);
        assert_eq!(scope.heap().inline_cap(id), slots);
        ids.push((id, class));
    }
    for &(id, class) in &ids {
        let granule = id.raw() as usize;
        let page = granule >> PAGE_SHIFT;
        assert!(page >= 1);
        assert_eq!(scope.heap().page_class[page], class as u8);
        assert_eq!(
            (granule - page * PAGE_GRANULES as usize) % class.granules_per_cell() as usize,
            0
        );
    }
    for index in 0..6u8 {
        let id = ids[3].0;
        let value = Value::from_i32(i32::from(index));
        assert!(scope.heap_mut().set_inline(id, index, value));
        assert_eq!(scope.heap().get_inline(id, index), Some(value));
    }
    assert!(!scope.heap_mut().set_inline(ids[3].0, 6, Value::TRUE));
    assert_eq!(scope.heap().get_inline(ids[3].0, 6), None);
    for index in 0..8u8 {
        let id = ids[4].0;
        let value = Value::from_i32(i32::from(index));
        assert!(scope.heap_mut().set_inline(id, index, value));
        assert_eq!(scope.heap().get_inline(id, index), Some(value));
    }
    assert_eq!(scope.heap().get_inline(ids[4].0, 8), None);
    assert!(!scope.heap_mut().set_inline(ids[0].0, 0, Value::TRUE));
    assert_eq!(scope.heap().get_inline(ids[0].0, 0), None);
    assert_eq!(scope.heap().get_inline(ids[1].0, 2), None);
}

#[test]
fn freed_cells_are_reused_and_not_live() {
    let mut heap = Heap::new();
    let id = {
        let mut scope = RootScope::new(&mut heap);
        let raw = scope
            .heap_mut()
            .alloc_object(SlabClass::Class2, ObjHeader::new(ObjectKind::Ordinary));
        let id = scope.root_obj(raw);
        assert!(scope.heap_mut().set_inline(id, 0, Value::from_i32(9)));
        id
    };
    let live_before = heap.live_bytes();
    assert!(heap.is_live(id));
    let mut hooks = crate::host::NoopHostHooks;
    let stats = crate::gc::collect(&mut heap, &[], &mut hooks);
    assert_eq!(stats.objects_freed, 1);
    assert!(!heap.is_live(id));
    assert_eq!(heap.kind_of(id), ObjectKind::Free);
    assert_eq!(heap.live_bytes(), live_before - 64);
    assert_eq!(heap.inline_cap(id), 4);
    if cfg!(feature = "gc_zeal") {
        assert_eq!(heap.get_inline(id, 0), Some(Value::DEAD_POISON));
    }
    let stats = crate::gc::collect(&mut heap, &[], &mut hooks);
    assert_eq!(stats.objects_freed, 0);
    let mut scope = RootScope::new(&mut heap);
    let raw = scope
        .heap_mut()
        .alloc_object(SlabClass::Class2, ObjHeader::new(ObjectKind::Ordinary));
    assert_eq!(raw, id);
}

#[test]
fn elements_pack_i32_then_promote_to_f64_then_values() {
    let mut arena = ElementsArena::new();
    let id = arena.alloc(ElementsKind::PackedI32(vec![1, 2, 3]));
    assert_eq!(arena.len(id), 3);
    assert_eq!(arena.get_elem(id, 0), Some(Value::from_i32(1)));
    assert!(arena.push(id, Value::from_i32(4)));
    assert_eq!(arena.get_elem(id, 3), Some(Value::from_i32(4)));
    assert!(arena.set_elem(id, 1, Value::from_f64(1.5)));
    assert_eq!(arena.get_elem(id, 1), Some(Value::from_f64(1.5)));
    assert!(matches!(arena.get(id), Some(ElementsKind::PackedF64(_))));
    assert_eq!(arena.get_elem(id, 3), Some(Value::from_f64(4.0)));
    assert!(arena.set_elem(id, 0, Value::from_i32(10)));
    assert_eq!(arena.get_elem(id, 0), Some(Value::from_f64(10.0)));
    assert!(arena.set_elem(id, 2, Value::from_string(StringId(200))));
    assert!(matches!(arena.get(id), Some(ElementsKind::PackedValues(_))));
    assert_eq!(
        arena.get_elem(id, 2),
        Some(Value::from_string(StringId(200)))
    );
    assert_eq!(arena.get_elem(id, 0), Some(Value::from_f64(10.0)));
    assert_eq!(arena.get_elem(id, 7), None);
    assert!(arena.set_elem(id, 6, Value::from_i32(6)));
    assert_eq!(arena.get_elem(id, 5), Some(Value::EMPTY));
    assert_eq!(arena.get_elem(id, 6), Some(Value::from_i32(6)));
    assert!(arena.free(id).is_some());
    assert_eq!(arena.live_len(), 0);
    assert_eq!(arena.get_elem(id, 0), None);
}

#[test]
fn elements_promotion_and_holes_and_sparse() {
    let mut arena = ElementsArena::new();
    let i32_id = arena.alloc(ElementsKind::PackedI32(vec![-1, 2]));
    assert!(arena.promote_to_f64(i32_id));
    assert!(matches!(
        arena.get(i32_id),
        Some(ElementsKind::PackedF64(_))
    ));
    assert!(arena.promote_to_values(i32_id));
    assert!(matches!(
        arena.get(i32_id),
        Some(ElementsKind::PackedValues(_))
    ));
    let empty_id = arena.alloc(ElementsKind::Empty);
    assert!(arena.set_elem(empty_id, 0, Value::from_i32(7)));
    assert!(matches!(
        arena.get(empty_id),
        Some(ElementsKind::InlineI32 {
            len: 1,
            data: [7, _, _]
        })
    ));
    let holes = arena.alloc(ElementsKind::Empty);
    assert!(arena.set_elem(holes, 2, Value::from_f64(2.5)));
    assert_eq!(arena.get_elem(holes, 0), Some(Value::EMPTY));
    assert_eq!(arena.get_elem(holes, 2), Some(Value::from_f64(2.5)));
    assert!(matches!(
        arena.get(holes),
        Some(ElementsKind::PackedValues(_))
    ));
    let sparse_id = arena.alloc(ElementsKind::Sparse(Box::default()));
    assert!(arena.set_elem(sparse_id, 1000, Value::TRUE));
    assert_eq!(arena.get_elem(sparse_id, 1000), Some(Value::TRUE));
    assert_eq!(arena.get_elem(sparse_id, 1), None);
    assert!(!arena.promote_to_f64(sparse_id));
    assert!(!arena.promote_to_values(sparse_id));
}

#[test]
fn arena_symbols_bigints_and_helpers_roundtrip() {
    let mut heap = Heap::new();
    let description = heap.alloc_latin1(b"tag");
    let symbol = heap.alloc_symbol(Some(description), false);
    assert_eq!(symbol, SymbolId(32));
    assert!(symbol.is_gc_managed());
    assert_eq!(
        heap.symbol(symbol).map(|data| data.description),
        Some(Some(description))
    );
    assert_eq!(heap.symbol(SymbolId(4)), None);
    let bigint = heap.alloc_bigint(crate::bigint::BigInt::from(123_456_789_012_345i64));
    assert_eq!(
        heap.bigint(bigint),
        Some(&crate::bigint::BigInt::from(123_456_789_012_345i64))
    );
    let closure = heap.alloc_closure(ClosureData::default());
    assert_eq!(closure, 1);
    let upvalue = heap.alloc_upvalue(UpvalueCell::closed(Value::TRUE));
    assert_eq!(upvalue.raw(), 1);
    let dict = {
        let mut d = DictObject::new();
        d.insert(Atom(1), Default::default(), Value::TRUE, Value::UNDEFINED);
        d
    };
    let dict_id = heap.alloc_dict(dict);
    assert_eq!(heap.dicts.get_raw(dict_id.raw()).map(|d| d.len()), Some(1));
    let overflow = heap.alloc_overflow(&[Value::from_i32(1), Value::from_i32(2)]);
    assert_eq!(overflow.room(), 4);
    let elements = heap.alloc_elements(ElementsKind::PackedI32(vec![3]));
    assert_eq!(
        heap.elements.get_elem(elements, 0),
        Some(Value::from_i32(3))
    );
}

#[test]
fn strong_value_visitor_follows_header_elements_overflow_and_dict() {
    let mut heap = Heap::new();
    let mut scope = RootScope::new(&mut heap);
    let child = {
        let raw = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, class0_header());
        scope.root_obj(raw)
    };
    let elements = scope
        .heap_mut()
        .alloc_elements(ElementsKind::PackedValues(vec![
            Value::from_object(child),
            Value::from_i32(4),
        ]));
    let mut header = ObjHeader::new(ObjectKind::Array);
    header.elements = Some(elements);
    let container = {
        let raw = scope.heap_mut().alloc_object(SlabClass::Class2, header);
        scope.root_obj(raw)
    };
    let mut seen = Vec::new();
    scope
        .heap()
        .visit_strong_values(container, &mut |value| seen.push(value));
    assert!(seen.contains(&Value::from_object(child)));
    assert!(seen.contains(&Value::from_i32(4)));
    assert_eq!(scope.heap().shapes.global_proto_epoch(), 0);
}

#[test]
fn buffer_accounting_stays_exact_through_random_mutations() {
    let mut heap = Heap::new();
    let mut state: u64 = 0x1234_5678_9abc_def1;
    let mut next = || {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (state >> 33) as usize
    };
    let id = {
        let mut scope = RootScope::new(&mut heap);
        let id = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, class0_header());
        scope.root_obj(id)
    };
    let elements = heap.alloc_elements(ElementsKind::Empty);
    {
        let mut header = heap.header(id);
        header.elements = Some(elements);
        heap.set_header(id, &header);
    }
    let dict = heap.alloc_dict(DictObject::new());
    let buffer = heap
        .array_buffers
        .alloc_id(crate::heap::ArrayBufferData::default());
    for step in 0..400 {
        match next() % 6 {
            0 => {
                if let Some(mut kind) = heap.elements.get_mut(elements) {
                    kind.set((next() % 4096) as u32, Value::from_i32(next() as i32));
                }
            }
            1 => {
                if let Some(mut kind) = heap.elements.get_mut(elements) {
                    kind.set((next() % 64) as u32, Value::from_i32(1));
                }
            }
            2 => {
                if let Some(mut d) = heap.dicts.get_raw_mut(dict.raw()) {
                    d.insert(
                        Atom((next() % 64) as u32 + 1),
                        crate::shape::PropertyFlags::DEFAULT,
                        Value::from_i32(1),
                        Value::UNDEFINED,
                    );
                }
            }
            3 => {
                if let Some(mut d) = heap.dicts.get_raw_mut(dict.raw()) {
                    d.remove(Atom((next() % 64) as u32 + 1));
                }
            }
            4 => {
                if let Some(mut b) = heap.array_buffers.get_raw_mut(buffer.get()) {
                    let _ = b.resize_owned(next() % 2048);
                }
            }
            _ => {
                let count = next() % 64;
                assert!(heap.reserve_outside(id, count).is_some());
            }
        }
        assert_eq!(heap.miscounted(), [], "step {step}");
    }
}

#[test]
fn same_bytes_borrow_updates_values_and_keeps_accounting_exact() {
    let mut heap = Heap::new();
    let dict = heap.alloc_dict(DictObject::new());
    let atom = Atom(7);
    let flags = crate::shape::PropertyFlags::DEFAULT;
    if let Some(mut d) = heap.dicts.get_raw_mut(dict.raw()) {
        d.insert(atom, flags, Value::from_i32(1), Value::UNDEFINED);
    }
    if let Some(mut d) = heap.dicts.get_raw_mut_same_bytes(dict.raw()) {
        d.insert(atom, flags, Value::from_i32(2), Value::UNDEFINED);
    }
    assert_eq!(heap.miscounted(), []);
    assert_eq!(
        heap.dicts
            .get_raw(dict.raw())
            .and_then(|d| d.get(atom))
            .map(|e| e.value),
        Some(Value::from_i32(2))
    );
}

#[test]
fn element_buffers_count_toward_live_bytes_and_collect() {
    let mut heap = Heap::new();
    let mut hooks = crate::host::NoopHostHooks;
    let id = {
        let mut scope = RootScope::new(&mut heap);
        let id = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, class0_header());
        scope.root_obj(id)
    };
    let elements = heap.alloc_elements(ElementsKind::PackedValues(vec![Value::from_i32(1); 1000]));
    {
        let mut header = heap.header(id);
        header.elements = Some(elements);
        heap.set_header(id, &header);
    }
    let with_elements = heap.live_bytes();
    assert!(with_elements >= 1000 * core::mem::size_of::<Value>());
    let stats = crate::gc::collect(&mut heap, &[Value::from_object(id)], &mut hooks);
    assert_eq!(heap.miscounted(), []);
    assert_eq!(stats.live_bytes, with_elements);
    let empty = crate::gc::collect(&mut heap, &[], &mut hooks);
    assert_eq!(empty.live_bytes, 0);
}

#[test]
fn a_sweep_frees_what_was_not_reached_and_reuses_the_slots() {
    let mut arena: Arena<Vec<Value>> = Arena::new();
    let slots: Vec<u32> = (0..4)
        .map(|count| arena.alloc_raw(vec![Value::TRUE; count]))
        .collect();
    arena.free_raw(slots[1]);
    arena.begin_collection(true, |_, _| {});
    assert_eq!(arena.settle(slots[2]).map(Vec::len), Some(2));
    assert_eq!(arena.settle(slots[2]), None);
    assert_eq!(arena.settle(slots[1]), None);
    let mut freed = Vec::new();
    let count = arena.sweep(true, |values| freed.push(values.len()));
    assert_eq!((count, freed), (2, vec![3, 0]));
    assert_eq!(arena.live_len(), 1);
    assert_eq!(arena.get_raw(slots[2]).map(Vec::len), Some(2));
    assert!(arena.accounting_exact());
    assert_eq!(arena.alloc_raw(Vec::new()), slots[0]);
}

#[test]
fn an_arena_gives_back_the_slots_behind_the_last_live_one() {
    let mut arena: Arena<Vec<Value>> = Arena::new();
    let slots: Vec<u32> = (0..10_000).map(|_| arena.alloc_raw(Vec::new())).collect();
    let peak = arena.capacity_bytes();
    let kept = [slots[1], slots[4], slots[6]];
    let collect = |arena: &mut Arena<Vec<Value>>| {
        arena.begin_collection(true, |_, _| {});
        assert!(kept.iter().all(|&slot| arena.settle(slot).is_some()));
        arena.sweep(true, drop);
        arena.trim(true);
    };
    collect(&mut arena);
    assert!(arena.capacity_bytes() < 1000 && peak > 200_000, "{peak}");
    assert_eq!((arena.live_len(), arena.slots_len()), (3, slots[6] + 1));
    assert!(kept.iter().all(|&slot| arena.get_raw(slot).is_some()));
    assert_eq!(arena.held_bytes(), 3 * size_of::<Option<Vec<Value>>>());
    let young: Vec<u32> = (0..6).map(|_| arena.alloc_raw(Vec::new())).collect();
    assert_eq!(young, [slots[0], slots[2], slots[3], slots[5], 8, 9]);
    arena.begin_collection(false, |_, _| panic!("nothing was written to"));
    assert!(arena.settle(young[5]).is_some() && arena.settle(kept[0]).is_none());
    assert_eq!((arena.sweep(false, drop), arena.live_len()), (5, 4));
    assert!(arena.accounting_exact());
    // An arena of which more than a quarter is in use stays as it is.
    // Making it smaller would only mean to let it grow again.
    for _ in 0..10_000 {
        arena.alloc_raw(Vec::new());
    }
    let len = arena.slots_len();
    arena.trim(true);
    assert_eq!(arena.slots_len(), len);
}

/// A page that does the same again needs the same room again. Giving it back in between would
/// make every list grow anew, and each step of that leaves a hole in Wasm memory.
#[test]
fn room_that_was_in_use_since_the_last_full_collection_stays() {
    let mut arena: Arena<Vec<Value>> = Arena::new();
    let collect = |arena: &mut Arena<Vec<Value>>, full: bool| {
        arena.begin_collection(full, |_, _| {});
        arena.sweep(full, drop);
        if full {
            arena.trim(false);
        }
        arena.capacity_bytes()
    };
    let burst = |arena: &mut Arena<Vec<Value>>| {
        for _ in 0..10_000 {
            arena.alloc_raw(Vec::new());
        }
    };
    burst(&mut arena);
    let peak = collect(&mut arena, true);
    assert!(peak > 200_000, "{peak}");
    for young in 0..3 {
        burst(&mut arena);
        for _ in 0..young {
            collect(&mut arena, false);
        }
        assert_eq!(collect(&mut arena, true), peak);
    }
    assert!(collect(&mut arena, true) < 1000);
}

#[test]
fn a_heap_only_shrinks_at_once_when_the_embedder_asks() {
    for asked in [false, true] {
        let mut heap = Heap::new();
        let hooks = &mut crate::host::NoopHostHooks;
        for _ in 0..1500 {
            let id = heap.alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary));
            heap.roots.push(Value::from_object(id));
        }
        let peak = heap.capacity_bytes();
        heap.roots.truncate(10);
        if asked {
            crate::gc::collect(&mut heap, &[], hooks);
        } else {
            crate::gc::collect_due(&mut heap, &[], hooks);
            assert!(heap.capacity_bytes() >= peak, "{peak}");
            crate::gc::collect_due(&mut heap, &[], hooks);
            if cfg!(feature = "lazy_sweep_zeal") {
                heap.complete_sweep();
            }
        }
        assert!(heap.capacity_bytes() * 3 < peak, "{asked} {peak}");
        assert_eq!(heap.object_count(), 10);
    }
}

#[test]
fn a_heap_gives_back_the_pages_behind_the_last_live_object() {
    let mut heap = Heap::new();
    let hooks = &mut crate::host::NoopHostHooks;
    let alloc = |heap: &mut Heap, count: i32| {
        for index in 0..count {
            let id = heap.alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary));
            heap.roots.push(Value::from_object(id));
            assert!(heap.set_inline(id, 0, Value::from_i32(index)));
        }
    };
    let read = |heap: &Heap, at: usize| {
        let id = heap.roots.values()[at].as_object().expect("object");
        heap.get_inline(id, 0).and_then(Value::as_i32)
    };
    alloc(&mut heap, 1200);
    let last = heap.roots.values()[1199].as_object().expect("object");
    let peak = heap.capacity_bytes();
    heap.roots.truncate(10);
    crate::gc::collect(&mut heap, &[], hooks);
    let trimmed = heap.capacity_bytes();
    assert!(trimmed * 3 < peak, "{peak} then {trimmed}");
    assert!(!heap.is_live(last));
    assert_eq!(heap.kind_of(last), ObjectKind::Free);
    assert_eq!((read(&heap, 0), read(&heap, 9)), (Some(0), Some(9)));
    alloc(&mut heap, 1200);
    assert_eq!((read(&heap, 9), read(&heap, 1209)), (Some(9), Some(1199)));
    heap.roots.truncate(1000);
    // The stress build has collected in between, so the dropped objects are old by now.
    // A young collection would keep them.
    let stats = if cfg!(feature = "gc_zeal") {
        crate::gc::collect(&mut heap, &[], hooks)
    } else {
        crate::gc::collect_young(&mut heap, &[], hooks)
    };
    assert_eq!(stats.objects_live, 1000);
    assert_eq!(read(&heap, 999), Some(989));
    assert_eq!(heap.miscounted(), []);
}

#[test]
fn a_young_sweep_only_looks_at_slots_that_were_handed_out() {
    let mut arena: Arena<Vec<Value>> = Arena::new();
    let slots: Vec<u32> = (0..6).map(|_| arena.alloc_raw(Vec::new())).collect();
    arena.begin_collection(true, |_, _| {});
    for &slot in &slots[..3] {
        arena.settle(slot);
    }
    assert_eq!(arena.sweep(true, drop), 3);
    assert_eq!(arena.candidates(false).count(), 0);
    let young: Vec<u32> = (0..5).map(|_| arena.alloc_raw(vec![Value::TRUE])).collect();
    assert_eq!(young, [slots[3], slots[4], slots[5], 7, 8]);
    let mut candidates: Vec<u32> = arena.candidates(false).collect();
    candidates.sort_unstable();
    assert_eq!(candidates, young);
    arena.begin_collection(false, |_, _| panic!("nothing was written to"));
    assert_eq!(arena.settle(slots[0]), None);
    assert!(arena.settle(young[1]).is_some() && arena.settle(young[4]).is_some());
    assert_eq!(arena.sweep(false, drop), 3);
    assert_eq!(arena.live_len(), 5);
    assert!(arena.accounting_exact());
    let reused: Vec<u32> = (0..4).map(|_| arena.alloc_raw(Vec::new())).collect();
    assert_eq!(reused, [7, slots[3], slots[5], 9]);
}

#[test]
fn an_arena_reports_the_parts_of_a_large_value_that_were_written_to() {
    let mut arena: Arena<ElementsKind> = Arena::new();
    let list = |len: usize| ElementsKind::PackedValues(vec![Value::NULL; len]);
    let [large, small] = [2000, 100].map(|len| arena.alloc_raw(list(len)));
    let numbers = arena.alloc_raw(ElementsKind::PackedI32(vec![0; 2000]));
    let collect = |arena: &mut Arena<ElementsKind>| {
        let (mut parts, mut whole) = (Vec::new(), Vec::new());
        arena.revisit_parts(|_, range| parts.push(range.start));
        arena.begin_collection(false, |raw, _| whole.push(raw));
        for raw in [large, small, numbers] {
            arena.settle(raw);
        }
        arena.sweep(false, drop);
        (parts, whole)
    };
    collect(&mut arena);
    assert_eq!(collect(&mut arena), (vec![], vec![]));
    for at in [1999, 5, 2000, 6] {
        assert!(arena.get_raw_mut_at(large, at).is_some());
    }
    assert!(arena.get_raw_mut_at(small, 5).is_some());
    assert!(arena.get_raw_mut_at(numbers, 5).is_some());
    assert_eq!(collect(&mut arena), (vec![0, 1920], vec![small, numbers]));
    // A number needs no report, and one about the whole value makes those about parts pointless.
    // The place of a value that was freed can belong to another one by now.
    assert!(
        arena
            .get_raw_mut_storing_at(large, 5, Value::TRUE)
            .is_some()
    );
    assert_eq!(collect(&mut arena), (vec![], vec![]));
    assert!(arena.get_raw_mut_at(large, 5).is_some());
    assert!(arena.get_raw_mut(large).is_some());
    assert_eq!(collect(&mut arena), (vec![], vec![large]));
    assert!(arena.get_raw_mut_at(large, 5).is_some());
    arena.free_raw(large);
    assert_eq!(arena.alloc_raw(list(2000)), large);
    assert_eq!(collect(&mut arena), (vec![], vec![]));
    for round in 0..3 {
        for at in 0..2000 {
            assert!(arena.get_raw_mut_at(large, at * 640 % 2000).is_some());
        }
        let (parts, whole) = collect(&mut arena);
        assert_eq!((parts.len(), whole), (0, vec![large]), "{round}");
    }
}

#[test]
fn an_arena_reports_each_old_slot_that_was_written_to_once() {
    let mut arena: Arena<Vec<Value>> = Arena::new();
    let slots: Vec<u32> = (0..5).map(|_| arena.alloc_raw(vec![Value::NULL])).collect();
    let revisited = |arena: &mut Arena<Vec<Value>>| {
        let mut raws = Vec::new();
        arena.begin_collection(false, |raw, _| raws.push(raw));
        raws
    };
    arena.get_raw_mut(slots[0]).expect("young slot").clear();
    assert!(revisited(&mut arena).is_empty());
    for &slot in &slots {
        arena.settle(slot);
    }
    let object = Value::from_object(ObjectId::from_raw(1024).expect("id"));
    arena.get_raw_mut(slots[1]).expect("slot").push(Value::TRUE);
    arena.get_raw_mut(slots[1]).expect("slot").push(Value::TRUE);
    arena.get_raw_mut_same_bytes(slots[2]).expect("slot")[0] = Value::TRUE;
    arena
        .get_raw_mut_storing(slots[3], Value::TRUE)
        .expect("slot")[0] = Value::TRUE;
    arena.get_raw_mut_storing(slots[4], object).expect("slot")[0] = object;
    assert_eq!(revisited(&mut arena), [slots[1], slots[2], slots[4]]);
    assert!(revisited(&mut arena).is_empty());
    arena.get_raw_mut(slots[1]).expect("slot").clear();
    arena.free_raw(slots[1]);
    assert!(revisited(&mut arena).is_empty());
    arena.revise(slots[2], Vec::clear);
    assert!(revisited(&mut arena).is_empty());
}

#[test]
fn a_copied_arena_counts_its_own_buffers_and_knows_what_is_old() {
    let mut arena: Arena<Vec<Value>> = Arena::new();
    let mut roomy = Vec::with_capacity(64);
    roomy.push(Value::NULL);
    let old = arena.alloc_raw(roomy);
    let written = arena.alloc_raw(vec![Value::NULL]);
    arena.begin_collection(true, |_, _| {});
    arena.settle(old);
    arena.settle(written);
    arena.sweep(true, drop);
    arena.get_raw_mut(written).expect("slot")[0] = Value::TRUE;
    let young = arena.alloc_raw(Vec::new());
    let mut copy = arena.clone();
    assert!(arena.accounting_exact() && copy.accounting_exact());
    assert!(copy.buffer_bytes() < arena.buffer_bytes());
    let mut revisited = Vec::new();
    copy.begin_collection(false, |raw, _| revisited.push(raw));
    assert_eq!(revisited, [written]);
    assert_eq!(copy.settle(old), None);
    assert_eq!(copy.sweep(false, drop), 1);
    assert!(copy.get_raw(young).is_none() && copy.get_raw(old).is_some());
    copy.free_raw(old);
    copy.free_raw(written);
    assert_eq!((copy.buffer_bytes(), copy.live_len()), (0, 0));
}

/// Cells and the buffers of their properties are in pages of the same size. How much the memory
/// for all of them grows at once makes no difference.
#[cfg(not(feature = "gc_zeal"))]
#[test]
fn every_new_page_asks_the_next_call_to_look_at_the_heap() {
    let mut heap = Heap::new();
    let mut looks = |cells: bool, bytes: usize, size: usize| {
        let mut count = 0;
        for _ in 0..(4 << 20) / bytes {
            heap.strings.call_limit = 1;
            if cells {
                heap.alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
            } else {
                heap.alloc_overflow(&vec![Value::NULL; size]);
            }
            count += usize::from(heap.call_limit() == 0);
        }
        count
    };
    assert_eq!(looks(true, 32, 0), 256);
    assert_eq!(looks(false, 4096, 512), 256);
}

#[test]
fn growing_a_heap_copies_little_of_it_and_never_adds_much_at_once() {
    const KB: usize = 1024 / GRANULE_BYTES;
    const MB: usize = 1024 * KB;
    let page = PAGE_GRANULES as usize;
    // Megabytes of cells, how often they moved on the way there and how many were copied.
    // The last one took 31 moves and 602 MiB when a large heap grew in steps of 2 MiB.
    for (goal_kb, moves, copied_mb, final_kb) in [
        (256, 4, 1, 256),
        (1024, 10, 4, 1024),
        (2048, 16, 12, 2112),
        (4096, 22, 29, 4320),
        (16384, 34, 135, 17936),
        (49152, 50, 655, 50704),
        (50176, 50, 655, 50704),
    ] {
        let (mut len, mut times, mut sum) = (page, 0, 0);
        while len < goal_kb * KB {
            let added = crate::platform::top_block_growth(len, page);
            assert!(added >= page && added <= 2 * MB, "{len}");
            times += 1;
            sum += len;
            len += added;
        }
        assert_eq!(
            (times, sum.div_ceil(MB), len),
            (moves, copied_mb, final_kb * KB),
            "{goal_kb}"
        );
    }
    assert_eq!(crate::platform::top_block_growth(0, page), page);
    assert_eq!(crate::platform::top_block_growth(128 * KB, page), 128 * KB);
    assert_eq!(crate::platform::top_block_growth(256 * KB, page), 128 * KB);
    assert_eq!(crate::platform::top_block_growth(16 * MB, page), 2 * MB);
    assert_eq!(crate::platform::top_block_growth(page, 4 * MB), 4 * MB);
    assert_eq!(growth(0, page), page);
    assert_eq!(growth(128 * KB, page), 128 * KB);
    assert_eq!(growth(256 * KB, page), 256 * KB);
    assert_eq!(growth(16 * MB, page), 16 * MB);
    assert_eq!(growth(page, 4 * MB), 4 * MB);
}

#[test]
fn numbers_in_an_old_array_do_not_concern_the_collector() {
    let mut arena = ElementsArena::new();
    let ints = arena.alloc(ElementsKind::PackedI32(vec![1, 2]));
    let floats = arena.alloc(ElementsKind::PackedF64(vec![0.5]));
    let mixed = arena.alloc(ElementsKind::PackedValues(vec![Value::NULL, Value::EMPTY]));
    let sparse = arena.alloc(ElementsKind::Sparse(Box::new(SparseElements::with_len(4))));
    let all = [ints, floats, mixed, sparse];
    arena.slots.begin_collection(true, |_, _| {});
    for id in all {
        arena.slots.settle(id.raw());
    }
    let one = Value::from_i32(1);
    let text = Value::from_string(StringId(200));
    assert_eq!(arena.overwrite(ints, 1, one), Some(()));
    assert_eq!(arena.overwrite(ints, 1, text), None);
    assert_eq!(arena.overwrite(ints, 2, one), None);
    assert_eq!(arena.overwrite(floats, 0, one), Some(()));
    assert_eq!(arena.overwrite(mixed, 0, one), Some(()));
    assert_eq!(arena.overwrite(mixed, 1, one), None);
    assert_eq!(arena.overwrite(sparse, 0, one), None);
    assert!(all.iter().all(|id| arena.slots.is_clean(id.raw())));
    assert_eq!(arena.overwrite(mixed, 0, text), Some(()));
    assert!(!arena.slots.is_clean(mixed.raw()));
    assert_eq!(arena.get_elem(floats, 0), Some(Value::from_f64(1.0)));
}

#[test]
fn a_copy_counts_the_room_that_its_own_buffers_have() {
    let mut arena: Arena<Vec<Value>> = Arena::new();
    let mut roomy = Vec::with_capacity(64);
    roomy.push(Value::TRUE);
    let slot = arena.alloc_raw(roomy);
    let mut copy = arena.clone();
    assert!(arena.accounting_exact() && copy.accounting_exact());
    copy.free_raw(slot);
    assert_eq!(copy.buffer_bytes(), 0);
    let built = crate::Realm::new_unshared().expect("built realm");
    assert_eq!(built.vm.heap.miscounted(), []);
    let copied = crate::Realm::new().expect("copied realm");
    assert_eq!(copied.vm.heap.miscounted(), []);
}

#[test]
fn closures_reuse_the_lists_of_dead_ones() {
    let mut heap = Heap::new();
    let mut hooks = crate::host::NoopHostHooks;
    let anchor = heap.alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Closure));
    heap.roots.push(Value::from_object(anchor));
    let cell = heap.alloc_upvalue(UpvalueCell::default());
    let anchor_list = heap.upval_lists.alloc_one(cell);
    let anchor_data = heap.alloc_closure(ClosureData {
        upvalues: anchor_list,
        ..ClosureData::default()
    });
    heap.set_payload(anchor, u64::from(anchor_data));
    let upvalues = heap.upval_lists.alloc_one(cell);
    let list_ptr = heap.upval_lists.slice(upvalues).as_ptr();
    let closure = heap.alloc_closure(ClosureData {
        upvalues,
        ..ClosureData::default()
    });
    crate::gc::collect(&mut heap, &[], &mut hooks);
    assert!(heap.closures.get_raw(closure).is_none());
    let large = heap.upval_lists.alloc_slice(&[cell; 9]);
    assert_eq!(heap.upval_lists.slice(large).len(), 9);
    let reused = heap.upval_lists.alloc_one(cell);
    assert_eq!(heap.upval_lists.slice(reused).len(), 1);
    assert_eq!(heap.upval_lists.slice(reused)[0].get(), cell);
    assert_eq!(heap.upval_lists.slice(reused).as_ptr(), list_ptr);
    heap.upval_lists.free(large);
    heap.upval_lists.free(reused);
    assert_eq!(heap.miscounted(), []);
}
/// A list that grows without asking lands above the table, which then has to be copied past it.
/// Each heap here has only one large arena, so no other one can ask in its place.
#[cfg(not(feature = "gc_zeal"))]
#[test]
fn arenas_of_rare_kinds_ask_for_room_before_they_grow() {
    macro_rules! moves_table {
        ($($arena:ident: $value:expr),* $(,)?) => {
            [$({
                let mut heap = Heap::new();
                while heap.$arena.imminent_growth().is_none() {
                    heap.$arena.alloc_raw($value);
                }
                let before = heap.cells.as_ptr();
                heap.ensure_arena_room();
                (stringify!($arena), heap.cells.as_ptr() != before)
            }),*]
        };
    }
    room::set_force_move_cells(true);
    let moved = moves_table! {
        weak_maps: WeakMapData::default(),
        weak_sets: WeakSetData::default(),
        weak_refs: WeakRefData::default(),
        finalization_registries: FinalizationRegistryData::default(),
        proxies: ProxyData::new(Value::NULL, Value::NULL),
        native_slots: NativeSlots::Outcome { value: Value::NULL, throws: false },
        stack_traces: StackTraceData::Override(Value::NULL),
    };
    room::set_force_move_cells(false);
    for (arena, moved) in moved {
        assert!(moved, "{arena}");
    }
}

/// When two arenas are close to growing, the room request sums both so the first growth cannot
/// take the only hole below the cell table and force the second one above it.
#[cfg(not(feature = "gc_zeal"))]
#[test]
fn ensure_arena_room_requests_room_for_all_imminent_arenas() {
    let mut heap = Heap::new();
    while heap.weak_maps.imminent_growth().is_none() {
        heap.weak_maps.alloc_raw(WeakMapData::default());
    }
    let first = heap.weak_maps.imminent_growth().expect("weak_maps");
    room::set_force_move_cells(true);
    heap.ensure_arena_room();
    assert_eq!(heap.last_room_request, (first.0, first.2));
    while heap.weak_sets.imminent_growth().is_none() {
        heap.weak_sets.alloc_raw(WeakSetData::default());
    }
    let second = heap.weak_sets.imminent_growth().expect("weak_sets");
    let before = heap.cells.as_ptr();
    heap.ensure_arena_room();
    room::set_force_move_cells(false);
    let expected_ptr = if first.1 >= second.1 {
        first.0
    } else {
        second.0
    };
    assert_eq!(heap.last_room_request, (expected_ptr, first.2 + second.2));
    assert_ne!(heap.cells.as_ptr(), before);
}

#[test]
fn settle_handles_duplicate_free_and_unresized_slots() {
    let mut arena: Arena<Vec<Value>> = Arena::new();
    let kept = arena.alloc_raw(vec![Value::TRUE]);
    let freed = arena.alloc_raw(vec![Value::FALSE]);
    arena.free_raw(freed);
    // Before `begin_collection`, `clean` has length 0, so `settle` must return `None` cleanly.
    // After resizing, a live slot settles once and a freed or out-of-range slot returns `None`.
    assert_eq!(arena.settle(kept), None);
    arena.begin_collection(true, |_, _| {});
    assert_eq!(arena.settle(kept).map(Vec::len), Some(1));
    assert_eq!(arena.settle(kept), None);
    assert_eq!(arena.settle(freed), None);
    assert_eq!(arena.settle(999), None);
}
#[test]
fn try_alloc_zeroed_bytes_and_array_buffer_oom() {
    assert_eq!(try_alloc_zeroed_bytes(0), Some(Vec::new()));
    let buf = try_alloc_zeroed_bytes(4096).expect("4 KiB buffer");
    assert_eq!(buf.len(), 4096);
    assert!(buf.iter().all(|&byte| byte == 0));
    assert_eq!(try_alloc_zeroed_bytes(usize::MAX), None);
    let ok = crate::eval_fresh(
        "new ArrayBuffer(0).byteLength === 0 && \
         new Uint8Array(new ArrayBuffer(4096)).every(x => x === 0)",
    )
    .expect("zeroed ArrayBuffer");
    assert_eq!(ok, "true");
    let err = crate::eval_fresh(
        "(() => { try { new ArrayBuffer(4294967296); return 'ok'; } catch (e) { return e.name; } })()",
    )
    .expect("oversized ArrayBuffer");
    assert_eq!(err, "RangeError");
}

#[test]
fn imminent_growth_stays_quiet_right_after_doubling_and_quarter_growth() {
    let mut arena: Arena<ElementsKind> = Arena::new();
    // Grow through doubling (>= 128 KiB) and quarter growth (>= 512 KiB): right after each
    // growth `imminent_growth` stays `None`, and it fires again before the next reallocation.
    for target_bytes in [128 * 1024, 640 * 1024] {
        while arena
            .imminent_growth()
            .is_none_or(|(_, old, _)| old < target_bytes)
        {
            arena.alloc_raw(ElementsKind::Empty);
        }
        let (_, old_before, _) = arena.imminent_growth().expect("imminent");
        let cap_before = arena.capacity_bytes();
        while arena.capacity_bytes() == cap_before {
            arena.alloc_raw(ElementsKind::Empty);
        }
        assert!(arena.capacity_bytes() > cap_before);
        assert!(arena.imminent_growth().is_none(), "old={old_before}");
    }
}

#[path = "empty_array_tests.rs"]
mod empty_array_tests;

#[path = "room_tests.rs"]
mod room_tests;

#[test]
fn packed_f64_push_steps_capacity_4_to_16_to_64_with_exact_bytes() {
    let mut heap = Heap::new();
    let mut init_f64 = Vec::with_capacity(4);
    init_f64.extend_from_slice(&[0.5, 1.5, 2.5, 3.5]);
    let floats = heap.alloc_elements(ElementsKind::PackedF64(init_f64));
    let mut init_i32 = Vec::with_capacity(4);
    init_i32.extend_from_slice(&[1, 2, 3, 4]);
    let ints = heap.alloc_elements(ElementsKind::PackedI32(init_i32));
    for (target_len, want_cap) in [(5, 16), (16, 16), (17, 64), (64, 64), (65, 128)] {
        while heap.elements.len(floats) < target_len {
            let n = heap.elements.len(floats);
            let next = heap.push_element(floats, Value::from_f64(f64::from(n) + 0.5));
            assert_eq!(next, Value::from_i32((n + 1) as i32));
        }
        let Some(ElementsKind::PackedF64(data)) = heap.elements.get(floats) else {
            panic!("expected PackedF64");
        };
        assert_eq!(data.len(), target_len as usize);
        assert_eq!(data.capacity(), want_cap);
        assert_eq!(
            heap.elements.buffer_bytes(),
            heap.elements.recompute_bytes()
        );
    }
    assert_eq!(
        heap.push_element(ints, Value::from_i32(5)),
        Value::from_i32(5)
    );
    let Some(ElementsKind::PackedI32(data)) = heap.elements.get(ints) else {
        panic!("expected PackedI32");
    };
    assert_eq!(data.capacity(), 8);
    assert_eq!(
        heap.elements.buffer_bytes(),
        heap.elements.recompute_bytes()
    );
}

#[test]
fn notice_buffers_detects_growth_in_all_variable_buffer_arenas() {
    let mut heap = Heap::new();
    heap.expect_growth();
    heap.strings.call_limit = 64;
    for i in 0..4096u32 {
        let mut reg = FinalizationRegistryData::default();
        reg.registrations.push(FinalizationRegistration {
            target: Value::UNDEFINED,
            held: Value::from_i32(i as i32),
            unregister_token: Value::UNDEFINED,
        });
        heap.finalization_registries.alloc_raw(reg);
    }
    heap.notice_buffers();
    assert_eq!(heap.call_limit(), 0);

    heap.expect_growth();
    heap.strings.call_limit = 64;
    for _ in 0..4096 {
        heap.weak_maps.alloc_raw(WeakMapData::default());
    }
    heap.notice_buffers();
    assert_eq!(heap.call_limit(), 0);
}

#[test]
fn cell_table_cas_isolates_heaps() {
    // Guarded CAS clear must not wipe another heap's cell-table hint.
    super::clear_cell_table_hint();
    assert!(room::claim_cell_table_hint(0, 0x1000));
    assert!(!room::claim_cell_table_hint(0, 0x2000));
    assert!(!super::clear_cell_table_hint_if(0x2000));
    assert_eq!(super::cell_table_hint(), 0x1000);
    assert!(super::clear_cell_table_hint_if(0x1000));
    assert_eq!(super::cell_table_hint(), 0);
}
