// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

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
