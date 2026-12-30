// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::vec;
use alloc::vec::Vec;

use crate::Engine;
use crate::heap::{ElementsKind, ObjHeader, ObjectKind, SlabClass};
use crate::value::{ShapeId, StringId, Value};
use crate::vm::Vm;

use super::{IndexEqMode, search_shortcut_fwd, search_shortcut_rev};

fn packed_array(vm: &mut Vm, values: Vec<Value>) -> Value {
    let mut header = ObjHeader::new(ObjectKind::Array);
    header.shape = ShapeId::DENSE_ARRAY;
    header.proto = vm.intrinsics.array_proto;
    let id = vm.heap.alloc_object(SlabClass::Class0, header);
    let elements = vm.heap.alloc_elements(ElementsKind::PackedValues(values));
    let mut header = vm.heap.header(id);
    header.elements = Some(elements);
    vm.heap.set_header(id, &header);
    Value::from_object(id)
}

#[test]
fn dense_string_search_handles_dynamic_static_utf16_and_mixed_values() {
    let source = r#"(() => {
        const arr = ["", "a", "\x7f", "alpha_beta", "alpha_betb", "short",
                     42, null, "\u03b1\u03b2"];
        const checks = [
            arr.indexOf("alpha_" + "beta") === 3,
            arr.indexOf("alpha_" + "betc") === -1,
            arr.indexOf("\u03b1" + "\u03b2") === 8,
            arr.indexOf("") === 0,
            arr.indexOf("a") === 1,
            arr.indexOf("\x7f") === 2,
            arr.indexOf("short", 3) === 5,
            arr.indexOf("a", 2) === -1,
            arr.includes("alpha_" + "beta"),
            !arr.includes("alpha_" + "betc"),
            arr.includes("\u03b1" + "\u03b2", 8),
            !arr.includes("alpha_" + "beta", 4),
            arr.lastIndexOf("alpha_" + "beta") === 3,
            arr.lastIndexOf("alpha_" + "betc") === -1,
            arr.lastIndexOf("\u03b1" + "\u03b2") === 8,
            arr.lastIndexOf("a") === 1,
            arr.lastIndexOf("short", 4) === -1,
            arr.lastIndexOf("a", 0) === -1,
            arr.indexOf(42) === 6,
            arr.includes(42),
            arr.lastIndexOf(42) === 6,
            arr.indexOf(null) === 7,
            arr.includes(null),
            arr.lastIndexOf(null) === 7,
            !arr.includes(undefined),
        ];
        Object.prototype[1] = "needle";
        try {
            const hole = [, "needle"];
            checks.push(hole.indexOf("needle") === 1);
            checks.push(hole.includes("needle"));
            checks.push(hole.lastIndexOf("needle") === 1);
        } finally {
            delete Object.prototype[1];
        }
        return checks.every(Boolean);
    })()"#;
    assert_eq!(crate::eval_fresh(source).unwrap(), "true");
}

#[test]
fn dense_string_search_matches_static_boundary_ids_against_dynamic_slices() {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let base = vm.enter_roots();
    let parent = vm.heap.strings.intern_utf16(&[0x03B1, b'a' as u16, 0x7F]);
    vm.root_temp(Value::from_string(parent));
    let dyn_a = vm.heap.strings.slice_view(parent, 1, 1);
    let dyn_del = vm.heap.strings.slice_view(parent, 2, 1);
    assert!(dyn_a.is_gc_managed());
    assert!(dyn_del.is_gc_managed());
    vm.root_temp(Value::from_string(dyn_a));
    vm.root_temp(Value::from_string(dyn_del));
    let static_a = StringId(u32::from(b'a') + 1);
    let static_del = StringId(128);
    let static_arr = packed_array(
        vm,
        vec![Value::from_string(static_a), Value::from_string(static_del)],
    );
    vm.root_temp(static_arr);
    let dyn_arr = packed_array(
        vm,
        vec![Value::from_string(dyn_a), Value::from_string(dyn_del)],
    );
    vm.root_temp(dyn_arr);
    let non_match_b = StringId(u32::from(b'b') + 1);
    let cases = [
        (static_arr, dyn_a, 0),
        (static_arr, dyn_del, 1),
        (dyn_arr, static_a, 0),
        (dyn_arr, static_del, 1),
    ];
    for (array, target, index) in cases {
        let wanted = Value::from_string(target);
        assert_eq!(
            search_shortcut_fwd(vm, array, wanted, IndexEqMode::StrictEq),
            Value::from_i32(index)
        );
        assert_eq!(
            search_shortcut_fwd(vm, array, wanted, IndexEqMode::SameValueZero),
            Value::TRUE
        );
        assert_eq!(
            search_shortcut_rev(vm, array, wanted),
            Value::from_i32(index)
        );
    }
    for array in [static_arr, dyn_arr] {
        for target in [non_match_b, StringId::EMPTY] {
            let wanted = Value::from_string(target);
            assert_eq!(
                search_shortcut_fwd(vm, array, wanted, IndexEqMode::StrictEq),
                Value::from_i32(-1)
            );
            assert_eq!(
                search_shortcut_fwd(vm, array, wanted, IndexEqMode::SameValueZero),
                Value::FALSE
            );
            assert_eq!(search_shortcut_rev(vm, array, wanted), Value::from_i32(-1));
        }
    }
    vm.exit_roots(base);
}

#[test]
fn packed_values_search_covers_array_from_numbers_holes_and_single_proto() {
    let source = r#"(() => {
        const nums = Array.from({ length: 32 }, (_, i) => (i * 7) % 31);
        const checks = [
            nums.indexOf(30) === 22,
            nums.indexOf(30.0) === 22,
            nums.includes(30),
            nums.indexOf(30, 22) === 22,
            nums.indexOf(30, 23) === -1,
            nums.indexOf(0) === 0,
            nums.indexOf(-0) === 0,
            nums.indexOf(0, 1) === 31,
            nums.lastIndexOf(0) === 31,
            nums.lastIndexOf(30) === 22,
            nums.indexOf(NaN) === -1,
            !nums.includes(NaN),
            nums.indexOf(30.5) === -1,
        ];
        for (const len of [0, 1, 2, 3, 4, 5, 7, 8, 9, 11]) {
            const arr = Array.from({ length: len }, (_, i) => i + 10);
            for (let target = 0; target < len; target++) {
                checks.push(arr.indexOf(target + 10) === target);
                checks.push(arr.includes(target + 10));
            }
            checks.push(arr.indexOf(999) === -1);
            checks.push(!arr.includes(999));
        }
        const mixed = [10n, 1, 2.5, -0, NaN, undefined];
        checks.push(mixed.indexOf(10n) === 0);
        checks.push(mixed.includes(10n));
        checks.push(mixed.indexOf(2.5) === 2);
        checks.push(mixed.indexOf(0) === 3);
        checks.push(mixed.indexOf(NaN) === -1);
        checks.push(mixed.includes(NaN));
        Object.prototype[0] = 77;
        try {
            const hole1 = [,];
            const val1 = ["x"];
            checks.push(hole1.indexOf(77) === 0);
            checks.push(hole1.includes(77));
            checks.push(hole1.lastIndexOf(77) === 0);
            checks.push(val1.indexOf("x") === 0);
            checks.push(val1.indexOf(77) === -1);
        } finally {
            delete Object.prototype[0];
        }
        return checks.every(Boolean);
    })()"#;
    assert_eq!(crate::eval_fresh(source).unwrap(), "true");
}

#[test]
fn packed_values_shortcut_matches_mixed_boxes_and_holes_across_chunks() {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let base = vm.enter_roots();
    let arr = packed_array(
        vm,
        vec![
            Value::from_i32(1),
            Value::from_f64(2.0),
            Value::from_i32(3),
            Value::from_f64(4.0),
            Value::from_f64(5.0),
            Value::from_i32(5),
            Value::from_f64(-0.0),
            Value::from_f64(f64::NAN),
            Value::from_i32(9),
        ],
    );
    vm.root_temp(arr);
    let strict = IndexEqMode::StrictEq;
    let same = IndexEqMode::SameValueZero;
    assert_eq!(
        search_shortcut_fwd(vm, arr, Value::from_i32(2), strict),
        Value::from_i32(1)
    );
    assert_eq!(
        search_shortcut_fwd(vm, arr, Value::from_f64(3.0), strict),
        Value::from_i32(2)
    );
    assert_eq!(
        search_shortcut_fwd(vm, arr, Value::from_i32(4), strict),
        Value::from_i32(3)
    );
    assert_eq!(
        search_shortcut_fwd(vm, arr, Value::from_i32(5), strict),
        Value::from_i32(4)
    );
    assert_eq!(
        search_shortcut_rev(vm, arr, Value::from_i32(5)),
        Value::from_i32(5)
    );
    assert_eq!(
        search_shortcut_fwd(vm, arr, Value::from_i32(0), strict),
        Value::from_i32(6)
    );
    assert_eq!(
        search_shortcut_fwd(vm, arr, Value::from_f64(f64::NAN), strict),
        Value::from_i32(-1)
    );
    assert_eq!(
        search_shortcut_fwd(vm, arr, Value::from_f64(f64::NAN), same),
        Value::TRUE
    );
    assert_eq!(
        search_shortcut_fwd(vm, arr, Value::from_i32(9), strict),
        Value::from_i32(8)
    );
    assert_eq!(
        search_shortcut_fwd(vm, arr, Value::from_i32(99), strict),
        Value::from_i32(-1)
    );
    assert_eq!(
        search_shortcut_fwd(vm, arr, Value::from_i32(99), same),
        Value::FALSE
    );

    let holed = packed_array(
        vm,
        vec![
            Value::from_i32(1),
            Value::from_i32(2),
            Value::from_i32(3),
            Value::from_i32(4),
            Value::EMPTY,
            Value::UNDEFINED,
        ],
    );
    vm.root_temp(holed);
    // The first search with a hole after a collection only notes the prototype and declines, so
    // that names are read for repeated searches alone. The answer is due from the second on.
    let _ = search_shortcut_fwd(vm, holed, Value::UNDEFINED, strict);
    assert_eq!(
        search_shortcut_fwd(vm, holed, Value::UNDEFINED, strict),
        Value::from_i32(5)
    );
    assert_eq!(
        search_shortcut_fwd(vm, holed, Value::UNDEFINED, same),
        Value::TRUE
    );
    vm.exit_roots(base);
}

#[test]
fn dense_string_search_handles_short_ascii_targets() {
    let source = r#"(() => {
        const cat = (a, b) => a + b;
        const items = Array.from({ length: 32 }, (_, i) => cat("item", String(i)));
        const checks = [
            items.includes("item0"),
            items.includes("item31"),
            items.indexOf("item17") === 17,
            items.lastIndexOf("item17") === 17,
            items.includes(cat("item", "3")),
        ];
        const mixed = [cat("ite", "m5"), "item6".slice(0), cat("item", "8")];
        checks.push(mixed.indexOf("item5") === 0);
        return checks.every(Boolean);
    })()"#;
    assert_eq!(crate::eval_fresh(source).unwrap(), "true");
}

#[test]
fn dense_string_search_matches_short_ascii_against_latin1_and_rope() {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let base = vm.enter_roots();
    let target = vm.heap.strings.intern_ascii(b"item5");
    let copy = vm.heap.strings.intern_ascii(b"item5");
    let latin1 = vm.heap.strings.intern_latin1(b"it\xe9m5");
    let left = vm.heap.strings.intern_latin1(b"item");
    let right = vm.heap.strings.intern_latin1(b"5");
    let rope = vm.heap.strings.rope(left, right);
    for id in [target, copy, latin1, rope] {
        vm.root_temp(Value::from_string(id));
    }
    let values = [latin1, copy, rope].map(Value::from_string).to_vec();
    let array = packed_array(vm, values);
    vm.root_temp(array);
    let wanted = Value::from_string(target);
    assert_eq!(
        search_shortcut_fwd(vm, array, wanted, IndexEqMode::StrictEq),
        Value::from_i32(1)
    );
    assert_eq!(search_shortcut_rev(vm, array, wanted), Value::from_i32(2));
    vm.exit_roots(base);
}
