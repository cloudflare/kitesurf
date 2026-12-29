// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#[cfg(not(feature = "gc_zeal"))]
use alloc::vec;
#[cfg(not(feature = "gc_zeal"))]
use alloc::vec::Vec;

#[cfg(not(feature = "gc_zeal"))]
use crate::heap::{ElementsKind, Heap, room};
#[cfg(not(feature = "gc_zeal"))]
use crate::value::Value;
use crate::Engine;

#[cfg(not(feature = "gc_zeal"))]
#[test]
fn room_checks_move_cells_for_dense_array_push_and_promotion() {
    struct ResetForceMove;
    impl Drop for ResetForceMove {
        fn drop(&mut self) {
            room::set_force_move_cells(false);
        }
    }
    room::set_force_move_cells(true);
    let _reset = ResetForceMove;

    let mut heap = Heap::new();
    let small = heap.alloc_elements(ElementsKind::PackedValues(vec![Value::NULL; 4]));
    let before = heap.cells.as_ptr();
    assert_eq!(heap.push_element(small, Value::NULL), Value::from_i32(5));
    assert_eq!(heap.cells.as_ptr(), before);

    let mut vals = Vec::with_capacity(8192);
    vals.resize(8192, Value::NULL);
    let val_id = heap.alloc_elements(ElementsKind::PackedValues(vals));
    let before = heap.cells.as_ptr();
    assert_eq!(
        heap.push_element(val_id, Value::TRUE),
        Value::from_i32(8193)
    );
    assert_ne!(heap.cells.as_ptr(), before);
    let before = heap.cells.as_ptr();
    assert_eq!(
        heap.push_element(val_id, Value::FALSE),
        Value::from_i32(8194)
    );
    assert_eq!(heap.cells.as_ptr(), before);

    let mut holey = Vec::with_capacity(8192);
    holey.resize(8192, Value::EMPTY);
    let holey_id = heap.alloc_elements(ElementsKind::PackedValues(holey));
    let before = heap.cells.as_ptr();
    assert_eq!(
        heap.fill_or_append_element(holey_id, 0, Value::TRUE),
        Some(true)
    );
    assert_eq!(heap.cells.as_ptr(), before);

    let mut ints = Vec::with_capacity(16_384);
    ints.resize(16_384, 1);
    let int_id = heap.alloc_elements(ElementsKind::PackedI32(ints));
    let before = heap.cells.as_ptr();
    assert_eq!(
        heap.push_element(int_id, Value::from_i32(2)),
        Value::from_i32(16_385)
    );
    assert_ne!(heap.cells.as_ptr(), before);
    let before = heap.cells.as_ptr();
    assert_eq!(
        heap.fill_or_append_element(int_id, 0, Value::TRUE),
        Some(true)
    );
    assert_ne!(heap.cells.as_ptr(), before);

    let mut floats = Vec::with_capacity(8192);
    floats.resize(8192, 1.5);
    let flt_id = heap.alloc_elements(ElementsKind::PackedF64(floats));
    let before = heap.cells.as_ptr();
    assert_eq!(
        heap.fill_or_append_element(flt_id, 8192, Value::from_f64(2.5)),
        Some(true)
    );
    assert_ne!(heap.cells.as_ptr(), before);

    let mut floats2 = Vec::with_capacity(16_384);
    floats2.resize(16_384, 1.5);
    let flt2_id = heap.alloc_elements(ElementsKind::PackedF64(floats2));
    let before = heap.cells.as_ptr();
    assert_eq!(
        heap.push_element(flt2_id, Value::TRUE),
        Value::from_i32(16_385)
    );
    assert_ne!(heap.cells.as_ptr(), before);
}

#[test]
fn dense_array_push_and_append_preserve_values_across_large_growth() {
    let mut engine = Engine::new().expect("engine");
    let out = engine
        .eval_script(
            "const vals = []; \
             for (let i = 0; i < 16400; i++) { \
                 vals.push(i === 0 || i === 16399 ? { a: i } : null); \
             } \
             const nums = []; \
             for (let i = 0; i < 16400; i++) nums.push(i); \
             nums.push(1.5, 'x'); \
             const flts = []; \
             for (let i = 0; i < 8200; i++) flts[i] = i + 0.5; \
             flts[0] = 'y'; \
             const filtered = nums.filter((v, i) => i >= 16398); \
             const mapped = Array.from(new Set([1, 2, 3]), (x) => x * 10); \
             Reflect.set(mapped, mapped.length, 40); \
             [vals.length, vals[0].a, vals[16399].a, nums.length, nums[16399], \
              nums[16400], nums[16401], flts.length, flts[0], flts[8199], \
              filtered.join(','), mapped.join(',')].join('|')",
        )
        .expect("eval");
    assert_eq!(
        out,
        "16400|0|16399|16402|16399|1.5|x|8200|y|8199.5|16398,16399,1.5,x|10,20,30,40"
    );
}

#[cfg(not(feature = "gc_zeal"))]
#[test]
fn dense_array_room_thresholds_skip_below_128kib_and_non_promoting_writes() {
    struct ResetForceMove;
    impl Drop for ResetForceMove {
        fn drop(&mut self) {
            room::set_force_move_cells(false);
        }
    }
    room::set_force_move_cells(true);
    let _reset = ResetForceMove;

    let mut heap = Heap::new();
    let mut vals = Vec::with_capacity(8191);
    vals.resize(8191, Value::NULL);
    let val_id = heap.alloc_elements(ElementsKind::PackedValues(vals));
    let before = heap.cells.as_ptr();
    assert_eq!(
        heap.push_element(val_id, Value::NULL),
        Value::from_i32(8192)
    );
    assert_eq!(heap.cells.as_ptr(), before);

    let mut ints = Vec::with_capacity(8192);
    ints.resize(8192, 1);
    let int_id = heap.alloc_elements(ElementsKind::PackedI32(ints));
    let before = heap.cells.as_ptr();
    assert_eq!(
        heap.push_element(int_id, Value::from_i32(9)),
        Value::from_i32(8193)
    );
    assert_eq!(heap.cells.as_ptr(), before);

    let mut floats = Vec::with_capacity(4096);
    floats.resize(4096, 1.5);
    let flt_id = heap.alloc_elements(ElementsKind::PackedF64(floats));
    let before = heap.cells.as_ptr();
    assert_eq!(
        heap.push_element(flt_id, Value::from_f64(2.5)),
        Value::from_i32(4097)
    );
    assert_eq!(heap.cells.as_ptr(), before);

    let mut ints_promote_below = Vec::with_capacity(16_382);
    ints_promote_below.resize(16_382, 1);
    let below_id = heap.alloc_elements(ElementsKind::PackedI32(ints_promote_below));
    let before = heap.cells.as_ptr();
    assert_eq!(
        heap.push_element(below_id, Value::TRUE),
        Value::from_i32(16_383)
    );
    assert_eq!(heap.cells.as_ptr(), before);

    let mut ints_promote_at = Vec::with_capacity(16_383);
    ints_promote_at.resize(16_383, 1);
    let at_id = heap.alloc_elements(ElementsKind::PackedI32(ints_promote_at));
    let before = heap.cells.as_ptr();
    assert_eq!(
        heap.push_element(at_id, Value::TRUE),
        Value::from_i32(16_384)
    );
    assert_ne!(heap.cells.as_ptr(), before);

    let mut ints_write = Vec::with_capacity(16_384);
    ints_write.resize(16_384, 1);
    let int_write_id = heap.alloc_elements(ElementsKind::PackedI32(ints_write));
    let before = heap.cells.as_ptr();
    assert_eq!(
        heap.fill_or_append_element(int_write_id, 0, Value::from_i32(7)),
        Some(true)
    );
    assert_eq!(heap.cells.as_ptr(), before);

    let mut floats_write = Vec::with_capacity(16_384);
    floats_write.resize(16_384, 1.5);
    let flt_write_id = heap.alloc_elements(ElementsKind::PackedF64(floats_write));
    let before = heap.cells.as_ptr();
    assert_eq!(
        heap.fill_or_append_element(flt_write_id, 0, Value::from_f64(3.5)),
        Some(true)
    );
    assert_eq!(heap.cells.as_ptr(), before);

    let empty_id = heap.alloc_elements(ElementsKind::Empty);
    let before = heap.cells.as_ptr();
    for i in 0..8 {
        assert_eq!(
            heap.push_element(empty_id, Value::from_i32(i)),
            Value::from_i32(i + 1)
        );
        assert_eq!(heap.cells.as_ptr(), before);
    }
    assert_eq!(
        heap.elements.buffer_bytes(),
        heap.elements.recompute_bytes()
    );
}
