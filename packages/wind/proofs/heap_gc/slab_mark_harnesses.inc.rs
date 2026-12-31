// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::{PopOutcome, leads_to_object, mark_object_header, pop_value_to_mark, root_slot_is_live};
use crate::heap::{
    FLAG_CLEAN, FLAG_EXTENSIBLE, Heap, ObjHeader, ObjectKind, PAGE_GRANULES, SLAB_CLASSES,
    SlabClass,
};
use crate::value::{ObjectId, ShapeId, Value};

fn recycle_class0_page_to_class2() -> (Heap, ObjectId, ObjectId, u64) {
    let mut heap = Heap::new_slab();
    let first = heap.alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
    let second = heap.alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
    assert_eq!(first.raw(), PAGE_GRANULES);
    assert_eq!(second.raw(), PAGE_GRANULES + 2);
    heap.free_heads = [0; SLAB_CLASSES];
    heap.bump_next = [0; SLAB_CLASSES];
    heap.bump_end = [0; SLAB_CLASSES];
    assert!(heap.mark_page_empty_if_unmarked(1, SlabClass::Class0 as u8));
    assert_eq!(heap.page_class[1], 0xFD);

    let reused = heap.alloc_object(SlabClass::Class2, ObjHeader::new(ObjectKind::Ordinary));
    assert_eq!(reused.raw(), first.raw());
    assert_eq!(second.raw(), reused.raw() + 2);
    assert_eq!(heap.page_class[1], SlabClass::Class2 as u8);
    heap.marks.resize(heap.cells.len());

    let payload_word: u64 = kani::any();
    for slot in 0..4u32 {
        heap.write_word(reused.raw(), 4 + slot, payload_word);
    }
    (heap, second, reused, payload_word)
}

fn mark_candidate_root(heap: &mut Heap, root: Value) -> (bool, Option<u32>, i64) {
    let accepted = root.is_gc_managed() && root_slot_is_live(heap, root);
    if !accepted {
        return (false, None, 0);
    }
    let mut str_clean = [0u64; 1];
    let outcome = pop_value_to_mark(
        &heap.cells,
        heap.marks.words_mut(),
        &mut str_clean,
        &[],
        root,
    );
    let PopOutcome::Object(raw) = outcome else {
        return (true, None, 0);
    };
    let mut newly_old = 0i64;
    mark_object_header(
        heap.cells.as_mut_slice(),
        heap.page_class.as_slice(),
        raw,
        false,
        &mut newly_old,
    );
    (true, Some(raw), newly_old)
}

#[kani::proof]
#[kani::unwind(18)]
fn prove_slab_page_recycle_is_live() {
    let mut heap = Heap::new_slab();
    let first = heap.alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
    let second = heap.alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
    heap.free_heads = [0; SLAB_CLASSES];
    heap.bump_next = [0; SLAB_CLASSES];
    heap.bump_end = [0; SLAB_CLASSES];
    assert!(heap.mark_page_empty_if_unmarked(1, SlabClass::Class0 as u8));

    // Check PAGE_EMPTY rejection before zeroing, while old Class0 headers are still non-Free.
    // Proves class_of_granule rejects empty pages independently of cell header contents.
    let empty_cand: u32 = kani::any();
    kani::assume(empty_cand >= 1 && empty_cand < 2 * PAGE_GRANULES + 8);
    let empty_id = ObjectId::from_raw(empty_cand).unwrap();
    assert!(!heap.is_live(empty_id), "empty page granule reported live");
    assert!(
        !root_slot_is_live(&heap, Value::from_object(empty_id)),
        "empty page root reported live"
    );

    let reused = heap.alloc_object(SlabClass::Class2, ObjHeader::new(ObjectKind::Ordinary));
    assert_eq!(reused.raw(), first.raw());
    assert_eq!(second.raw(), reused.raw() + 2);
    let payload_word: u64 = kani::any();
    for slot in 0..4u32 {
        heap.write_word(reused.raw(), 4 + slot, payload_word);
    }

    assert!(
        leads_to_object(&heap, Value::from_object(reused)),
        "live allocated object start rejected by leads_to_object"
    );

    let cand: u32 = kani::any();
    kani::assume(cand >= 1 && cand < 2 * PAGE_GRANULES + 8);
    let id = ObjectId::from_raw(cand).unwrap();
    let expected = cand == reused.raw();
    assert_eq!(
        heap.is_live(id),
        expected,
        "is_live disagreed with allocated cell start"
    );
    assert_eq!(
        root_slot_is_live(&heap, Value::from_object(id)),
        expected,
        "root_slot_is_live disagreed with allocated cell start"
    );

    kani::cover!(cand == second.raw(), "stale Class0 interior granule tested");
    kani::cover!(cand == reused.raw(), "live Class2 start accepted");
    kani::cover!(cand == reused.raw() + 4, "unallocated Class2 slot rejected");
    kani::cover!(cand < PAGE_GRANULES, "reserved page zero granule rejected");
}

#[kani::proof]
#[kani::unwind(18)]
fn prove_slab_page_recycle_mark_payload() {
    let (mut heap, second, reused, payload_word) = recycle_class0_page_to_class2();
    let header_before = heap.cells[reused.raw() as usize + 1][1];
    assert_eq!(header_before & u64::from(FLAG_CLEAN), 0);

    let cand: u32 = kani::any();
    kani::assume(cand >= 1 && cand < 2 * PAGE_GRANULES + 8);
    let id = ObjectId::from_raw(cand).unwrap();
    let root = Value::from_object(id);

    let (accepted, marked_raw, newly_old) = mark_candidate_root(&mut heap, root);

    // Every inline payload slot of the live Class2 cell must remain bit-for-bit intact.
    // Any header flag write through an interior granule would alter payload words here.
    let payload_intact = heap.get_word(reused.raw(), 4) == payload_word
        && heap.get_word(reused.raw(), 5) == payload_word
        && heap.get_word(reused.raw(), 6) == payload_word
        && heap.get_word(reused.raw(), 7) == payload_word;
    assert!(
        payload_intact,
        "marking modified an inline payload slot of live Class2 object"
    );

    if cand == reused.raw() {
        assert!(accepted, "live Class2 object start was not accepted");
        assert_eq!(marked_raw, Some(reused.raw()));
        assert!(heap.marks.contains(reused.raw()), "live object not marked");
        assert_eq!(newly_old, 1);
        assert_ne!(
            heap.cells[reused.raw() as usize + 1][1] & u64::from(FLAG_CLEAN),
            0,
            "FLAG_CLEAN not set on live object header"
        );
    } else {
        assert!(
            !heap.marks.contains(cand),
            "non-live or interior granule received a mark bit"
        );
        assert_eq!(
            heap.cells[reused.raw() as usize + 1][1],
            header_before,
            "non-live candidate altered live object header"
        );
    }

    let d_looks_non_free =
        ((payload_word >> 16) & 0xFF) != 0 && (payload_word & u64::from(FLAG_CLEAN)) == 0;
    kani::cover!(
        cand == second.raw() && d_looks_non_free,
        "stale Class0 interior granule with non-Free payload word"
    );
    kani::cover!(cand == reused.raw(), "live Class2 object start marked");
}

fn check_class_range_mark(min_new_class: u8, max_new_class: u8) {
    let old_class_u8: u8 = kani::any();
    let new_class_u8: u8 = kani::any();
    kani::assume(
        old_class_u8 < 5 && new_class_u8 >= min_new_class && new_class_u8 <= max_new_class,
    );
    let old_class = SlabClass::from_u8(old_class_u8).unwrap();
    let new_class = SlabClass::from_u8(new_class_u8).unwrap();

    let new_stride = new_class.granules_per_cell();
    let old_stride = old_class.granules_per_cell();
    let live_offset: u32 = kani::any();
    kani::assume(live_offset <= PAGE_GRANULES - new_stride);
    kani::assume(live_offset.is_multiple_of(new_stride));

    let mut heap = Heap::new_slab_with_page(new_class, true);

    let live_raw = PAGE_GRANULES + live_offset;
    let word0 = u64::from(ShapeId::EMPTY.0);
    let word3 = u64::from(FLAG_EXTENSIBLE)
        | (u64::from(ObjectKind::Ordinary.as_u8()) << 16)
        | (u64::from(new_class.inline_slots()) << 24);
    heap.cells[live_raw as usize] = [word0, 0];
    heap.cells[live_raw as usize + 1] = [0, word3];

    let inline_slots = u32::from(new_class.inline_slots());
    let inline_granules = usize::from(new_class.inline_slots()) / 2;
    let payload_word: u64 = kani::any();
    for g in 0..4usize {
        if g < inline_granules {
            heap.cells[live_raw as usize + 2 + g] = [payload_word, payload_word];
        }
    }

    let live_id = ObjectId::from_raw(live_raw).unwrap();
    assert!(
        leads_to_object(&heap, Value::from_object(live_id)),
        "live aligned object start rejected by leads_to_object"
    );

    let cand: u32 = kani::any();
    kani::assume(cand >= 1 && cand < 2 * PAGE_GRANULES + 8);
    let cand_id = ObjectId::from_raw(cand).unwrap();
    let expected = cand == live_raw;
    assert_eq!(heap.is_live(cand_id), expected);

    let (accepted, _, _) = mark_candidate_root(&mut heap, Value::from_object(cand_id));
    assert_eq!(accepted, expected);

    if inline_slots > 0 {
        let check_slot: u32 = kani::any();
        kani::assume(check_slot < inline_slots);
        assert_eq!(
            heap.get_word(live_raw, 4 + check_slot),
            payload_word,
            "marking modified an inline payload slot"
        );
    }

    if expected {
        assert!(heap.marks.contains(live_raw));
        assert_ne!(
            heap.cells[live_raw as usize + 1][1] & u64::from(FLAG_CLEAN),
            0
        );
    } else {
        assert!(!heap.marks.contains(cand));
    }

    let stale_in_interior = cand > live_raw
        && cand < live_raw + new_stride
        && (cand - PAGE_GRANULES).is_multiple_of(old_stride);
    kani::cover!(
        old_class != new_class && stale_in_interior,
        "stale smaller-class granule inside larger cell"
    );
    kani::cover!(cand == live_raw, "live aligned object start accepted");
}

#[kani::proof]
#[kani::unwind(6)]
fn prove_slab_lower_classes_mark() {
    check_class_range_mark(0, 2);
}

#[kani::proof]
#[kani::unwind(6)]
fn prove_slab_upper_classes_mark() {
    check_class_range_mark(3, 4);
}
