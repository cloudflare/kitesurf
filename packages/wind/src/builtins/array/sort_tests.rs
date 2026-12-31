// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::String;

use crate::value::{ElementsId, ObjectId, Value};
use crate::vm::FUEL_EXHAUSTED_MESSAGE;
use crate::{ElementsKind, Engine, eval_fresh};

fn object_of(engine: &mut Engine, name: &str) -> ObjectId {
    engine
        .eval_value(name)
        .expect(name)
        .as_object()
        .expect("array")
}

fn elements_id(engine: &mut Engine, name: &str) -> ElementsId {
    let id = object_of(engine, name);
    engine.realm().vm.heap.elements_of(id).expect("elements")
}

fn assert_packed_values_len(engine: &Engine, name: &str, elements: ElementsId, len: usize) {
    let heap = &engine.realm().vm.heap;
    let kind = heap.elements.get(elements);
    assert!(
        matches!(kind, Some(ElementsKind::PackedValues(data)) if data.len() == len),
        "{name}: expected PackedValues of length {len}, got {kind:?}"
    );
}

fn assert_packed_values_all_i32(engine: &Engine, elements: ElementsId) {
    let heap = &engine.realm().vm.heap;
    match heap.elements.get(elements) {
        Some(ElementsKind::PackedValues(data)) => {
            assert!(data.iter().all(|value| value.is_i32()), "all i32");
        }
        _ => panic!("expected PackedValues"),
    }
}

fn assert_mixed_asc_slots(engine: &Engine, elements: ElementsId) {
    let heap = &engine.realm().vm.heap;
    let Some(ElementsKind::PackedValues(data)) = heap.elements.get(elements) else {
        panic!("expected PackedValues");
    };
    assert_eq!(data[0], Value::from_i32(i32::MIN));
    assert_eq!(data[1], Value::from_i32(-2));
    assert!(data[2].is_f64() && data[2].as_f64_unchecked().to_bits() == (-0.0_f64).to_bits());
    assert_eq!(data[3], Value::from_i32(0));
    assert!(data[4].is_f64() && data[4].as_f64_unchecked() == 0.5);
    assert!(data[5].is_f64() && data[5].as_f64_unchecked() == 1.5);
    assert_eq!(data[6], Value::from_i32(3));
    assert_eq!(data[7], Value::from_i32(i32::MAX));
}

fn assert_mixed_desc_slots(engine: &Engine, elements: ElementsId) {
    let heap = &engine.realm().vm.heap;
    let Some(ElementsKind::PackedValues(data)) = heap.elements.get(elements) else {
        panic!("expected PackedValues");
    };
    assert!(data[4].is_f64() && data[4].as_f64_unchecked().to_bits() == (-0.0_f64).to_bits());
    assert_eq!(data[5], Value::from_i32(0));
}

#[test]
fn packed_values_numeric_sort_preserves_storage_and_representations() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var fmt = (v) => Object.is(v, -0) ? '-0' : String(v); \
             var fromInts = Array.from({ length: 32 }, \
                 ((_, i) => (i * 7) % 31).bind(null)); \
             var fromMixed = Array.from({ length: 8 }, \
                 ((_, i) => i === 0 ? 3 : i === 1 ? 1.5 : i === 2 ? -2 : \
                     i === 3 ? 0.5 : i === 4 ? 2147483647 : \
                     i === 5 ? -2147483648 : i === 6 ? -0 : 0).bind(null)); \
             var newArr = new Array(5); \
             newArr[0] = 4; newArr[1] = 1.5; newArr[2] = -0; \
             newArr[3] = 0; newArr[4] = -3; \
             var overwritten = ['a', null, true, {}]; \
             overwritten[0] = 3; overwritten[1] = 1; \
             overwritten[2] = 4; overwritten[3] = 2; 0",
        )
        .expect("setup");

    let ints_elements = elements_id(&mut engine, "fromInts");
    assert_packed_values_len(&engine, "fromInts", ints_elements, 32);
    let mixed_elements = elements_id(&mut engine, "fromMixed");
    assert_packed_values_len(&engine, "fromMixed", mixed_elements, 8);
    let new_elements = elements_id(&mut engine, "newArr");
    assert_packed_values_len(&engine, "newArr", new_elements, 5);
    let overwritten_elements = elements_id(&mut engine, "overwritten");
    assert_packed_values_len(&engine, "overwritten", overwritten_elements, 4);

    assert_eq!(
        engine
            .eval_script(
                "fromInts.sort((a, b) => a - b); \
                 fromInts[0] === 0 && fromInts[1] === 0 && fromInts[31] === 30 && \
                 fromInts.slice(1).every((v, i) => v === i)"
            )
            .expect("fromInts asc"),
        "true"
    );
    assert_eq!(elements_id(&mut engine, "fromInts"), ints_elements);
    assert_packed_values_len(&engine, "fromInts", ints_elements, 32);
    assert_packed_values_all_i32(&engine, ints_elements);

    assert_eq!(
        engine
            .eval_script(
                "fromInts.sort((a, b) => b - a); \
                 fromInts[0] === 30 && fromInts[30] === 0 && fromInts[31] === 0"
            )
            .expect("fromInts desc"),
        "true"
    );
    assert_eq!(elements_id(&mut engine, "fromInts"), ints_elements);
    assert_packed_values_len(&engine, "fromInts", ints_elements, 32);
    assert_packed_values_all_i32(&engine, ints_elements);

    assert_eq!(
        engine
            .eval_script("fromMixed.sort((a, b) => a - b); fromMixed.map(fmt).join(',')")
            .expect("fromMixed asc"),
        "-2147483648,-2,-0,0,0.5,1.5,3,2147483647"
    );
    assert_eq!(elements_id(&mut engine, "fromMixed"), mixed_elements);
    assert_packed_values_len(&engine, "fromMixed", mixed_elements, 8);
    assert_mixed_asc_slots(&engine, mixed_elements);

    assert_eq!(
        engine
            .eval_script("fromMixed.sort((a, b) => b - a); fromMixed.map(fmt).join(',')")
            .expect("fromMixed desc"),
        "2147483647,3,1.5,0.5,-0,0,-2,-2147483648"
    );
    assert_eq!(elements_id(&mut engine, "fromMixed"), mixed_elements);
    assert_packed_values_len(&engine, "fromMixed", mixed_elements, 8);
    assert_mixed_desc_slots(&engine, mixed_elements);

    assert_eq!(
        engine
            .eval_script("newArr.sort((a, b) => a - b); newArr.map(fmt).join(',')")
            .expect("newArr asc"),
        "-3,-0,0,1.5,4"
    );
    assert_eq!(
        engine
            .eval_script("newArr.sort((a, b) => b - a); newArr.map(fmt).join(',')")
            .expect("newArr desc"),
        "4,1.5,-0,0,-3"
    );
    assert_eq!(elements_id(&mut engine, "newArr"), new_elements);
    assert_packed_values_len(&engine, "newArr", new_elements, 5);

    assert_eq!(
        engine
            .eval_script("overwritten.sort((a, b) => a - b); overwritten.join(',')")
            .expect("overwritten asc"),
        "1,2,3,4"
    );
    assert_eq!(
        engine
            .eval_script("overwritten.sort((a, b) => b - a); overwritten.join(',')")
            .expect("overwritten desc"),
        "4,3,2,1"
    );
    assert_eq!(
        elements_id(&mut engine, "overwritten"),
        overwritten_elements
    );
    assert_packed_values_len(&engine, "overwritten", overwritten_elements, 4);
    assert_packed_values_all_i32(&engine, overwritten_elements);
    assert_eq!(engine.realm().vm.heap.miscounted(), []);
}

fn eval(source: &str) -> String {
    eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn formatted(body: &str) -> String {
    format!(
        "(() => {{ const f = (v) => Object.is(v, -0) ? '-0' : String(v); \
         const origFrom = Array.from; \
         Array.from = function () {{ return Reflect.apply(origFrom, Array, arguments); }}; \
         {body} }})()"
    )
}

#[test]
fn packed_values_numeric_sort_edge_cases_and_fallbacks_match_v8() {
    let cases: &[(&str, &str)] = &[
        (
            "return Array.from({ length: 6 }, (_, i) => [0, -0, 1, -0, 0, -1][i]) \
             .sort((a, b) => a - b).map(f).join(',');",
            "-1,0,-0,-0,0,1",
        ),
        (
            "return Array.from({ length: 6 }, (_, i) => [0, -0, 1, -0, 0, -1][i]) \
             .sort((a, b) => b - a).map(f).join(',');",
            "1,0,-0,-0,0,-1",
        ),
        (
            "const a = Array.from({ length: 40 }, (_, i) => \
                 [0, -0, 1, -1, 0, -0, 2, -2][i % 8]); \
             a.sort((x, y) => x - y); \
             return a.filter((v) => v === 0).map(f).join(',');",
            "0,-0,0,-0,0,-0,0,-0,0,-0,0,-0,0,-0,0,-0,0,-0,0,-0",
        ),
        (
            "const a = Array.from({ length: 40 }, (_, i) => \
                 [0, -0, 1, -1, 0, -0, 2, -2][i % 8]); \
             a.sort((x, y) => y - x); \
             return a.filter((v) => v === 0).map(f).join(',');",
            "0,-0,0,-0,0,-0,0,-0,0,-0,0,-0,0,-0,0,-0,0,-0,0,-0",
        ),
        (
            "return Array.from({ length: 5 }, (_, i) => \
                 [2147483647, -2147483648, 2147483646, -2147483647, 0][i]) \
             .sort((a, b) => a - b).map(f).join(',');",
            "-2147483648,-2147483647,0,2147483646,2147483647",
        ),
        (
            "return Array.from({ length: 5 }, (_, i) => \
                 [2147483647, -2147483648, 2147483646, -2147483647, 0][i]) \
             .sort((a, b) => b - a).map(f).join(',');",
            "2147483647,2147483646,0,-2147483647,-2147483648",
        ),
        (
            "return Array.from({ length: 6 }, (_, i) => \
                 [1e308, -1e308, 5e-324, -5e-324, 0, -0][i]) \
             .sort((a, b) => a - b).map(f).join(',');",
            "-1e+308,-5e-324,0,-0,5e-324,1e+308",
        ),
        (
            "return Array.from({ length: 6 }, (_, i) => \
                 [1e308, -1e308, 5e-324, -5e-324, 0, -0][i]) \
             .sort((a, b) => b - a).map(f).join(',');",
            "1e+308,5e-324,0,-0,-5e-324,-1e+308",
        ),
        (
            "return Array.from({ length: 2 }, (_, i) => [9, -2][i]) \
             .sort((a, b) => a - b).map(f).join(',');",
            "-2,9",
        ),
        (
            "return Array.from({ length: 2 }, (_, i) => [9, -2][i]) \
             .sort((a, b) => b - a).map(f).join(',');",
            "9,-2",
        ),
        (
            "return Array.from({ length: 3 }, (_, i) => [3, -1, 2][i]) \
             .sort((a, b) => a - b).map(f).join(',');",
            "-1,2,3",
        ),
        (
            "return Array.from({ length: 3 }, (_, i) => [3, -1, 2][i]) \
             .sort((a, b) => b - a).map(f).join(',');",
            "3,2,-1",
        ),
        (
            "return Array.from({ length: 5 }, (_, i) => [3, NaN, 1, NaN, 2][i]) \
             .sort((a, b) => a - b).map(f).join(',');",
            "3,NaN,1,NaN,2",
        ),
        (
            "return Array.from({ length: 5 }, (_, i) => [3, NaN, 1, NaN, 2][i]) \
             .sort((a, b) => b - a).map(f).join(',');",
            "3,NaN,2,1,NaN",
        ),
        (
            "return Array.from({ length: 7 }, (_, i) => \
                 [3, Infinity, -Infinity, 1, 0, -0, 2][i]) \
             .sort((a, b) => a - b).map(f).join(',');",
            "-Infinity,0,-0,1,2,3,Infinity",
        ),
        (
            "return Array.from({ length: 7 }, (_, i) => \
                 [3, Infinity, -Infinity, 1, 0, -0, 2][i]) \
             .sort((a, b) => b - a).map(f).join(',');",
            "Infinity,3,2,1,0,-0,-Infinity",
        ),
        (
            "const a = Array.from({ length: 5 }, (_, i) => \
                 [3, undefined, 1, undefined, 2][i]); \
             a.sort((x, y) => x - y); \
             return [a.length, a.join(), a[3] === undefined, a[4] === undefined].join('|');",
            "5|1,2,3,,|true|true",
        ),
        (
            "const a = new Array(5); a[0] = 3; a[2] = 1; a[4] = 2; \
             a.sort((x, y) => x - y); \
             return [a.length, 0 in a, 1 in a, 2 in a, 3 in a, 4 in a, \
                 a[0], a[1], a[2]].join(',');",
            "5,true,true,true,false,false,1,2,3",
        ),
        (
            "const a = Array.from({ length: 2 }, (_, i) => 2 - i); a.length = 4; \
             a.sort((x, y) => x - y); \
             return [a.length, 0 in a, 1 in a, 2 in a, 3 in a, a[0], a[1]].join(',');",
            "4,true,true,false,false,1,2",
        ),
        (
            "let calls = 0; const obj = { valueOf() { calls++; return 1; } }; \
             const a = Array.from({ length: 4 }, (_, i) => [3, obj, 4, 2][i]); \
             a.sort((x, y) => x - y); \
             return [calls > 0, a.map(Number).join(',')].join('|');",
            "true|1,2,3,4",
        ),
        (
            "const a = Array.from({ length: 6 }, (_, i) => \
                 [3, '1', true, { tag: 'two', valueOf() { return 2; } }, 0, null][i]); \
             a.sort((x, y) => x - y); \
             return a.map((v) => v === null ? 'null' : \
                 typeof v === 'object' ? v.tag : String(v)).join(',');",
            "0,null,1,true,two,3",
        ),
        (
            "try { Array.from({ length: 2 }, (_, i) => [1n, 2][i]) \
                 .sort((a, b) => a - b); return 'ok'; } catch (e) { return e.name; }",
            "TypeError",
        ),
        (
            "try { Array.from({ length: 2 }, (_, i) => [Symbol(), 2][i]) \
                 .sort((a, b) => a - b); return 'ok'; } catch (e) { return e.name; }",
            "TypeError",
        ),
        (
            "try { Object.freeze(Array.from({ length: 4 }, (_, i) => 4 - i)) \
                 .sort((a, b) => a - b); return 'ok'; } catch (e) { return e.name; }",
            "TypeError",
        ),
        (
            "let gets = 0; let sets = 0; \
             const a = Array.from({ length: 4 }, (_, i) => 4 - i); \
             Object.defineProperty(a, 1, { \
                 get() { gets++; return 2; }, set(v) { sets++; } }); \
             a.sort((x, y) => x - y); return [gets > 0, sets > 0].join(',');",
            "true,true",
        ),
    ];
    for (body, expected) in cases {
        assert_eq!(eval(&formatted(body)), *expected, "{body}");
    }
}

#[test]
fn packed_values_numeric_sort_charges_fuel_and_leaves_untouched_on_exhaustion() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var big = Array.from({ length: 200 }, \
                 ((_, i) => (i * 73) % 200).bind(null)); \
             var bigFail = Array.from({ length: 200 }, \
                 ((_, i) => (i * 73) % 200).bind(null)); \
             var mixed = Array.from({ length: 200 }, \
                 ((_, i) => i === 0 ? 0.5 : (i * 73) % 200).bind(null)); \
             var mixedFail = Array.from({ length: 200 }, \
                 ((_, i) => i === 0 ? 0.5 : (i * 73) % 200).bind(null)); \
             var nanArr = Array.from({ length: 4 }, \
                 ((_, i) => [3, NaN, 1, 2][i]).bind(null)); \
             var strArr = Array.from({ length: 4 }, \
                 ((_, i) => [3, '1', 2, 0][i]).bind(null)); \
             var cmpAsc = (a, b) => a - b; \
             var nanCmp = (a, b) => a - b; 0",
        )
        .expect("fuel setup");
    for (name, len) in [
        ("big", 200),
        ("bigFail", 200),
        ("mixed", 200),
        ("mixedFail", 200),
        ("nanArr", 4),
        ("strArr", 4),
    ] {
        let elements = elements_id(&mut engine, name);
        assert_packed_values_len(&engine, name, elements, len);
    }

    engine.realm_mut().vm.reset_fuel(100);
    assert_eq!(
        engine
            .eval_script("big.sort(cmpAsc)[199]")
            .expect("big fuel 100"),
        "199"
    );
    assert_eq!(engine.realm().vm.fuel, 50);
    engine.realm_mut().vm.reset_fuel(u64::MAX);
    assert_eq!(
        engine
            .eval_script("big.every((v, i) => v === i)")
            .expect("big sorted"),
        "true"
    );

    engine.realm_mut().vm.reset_fuel(50);
    let error = engine
        .eval_script("bigFail.sort(cmpAsc)")
        .expect_err("bigFail fuel 50");
    assert_eq!(error.message, FUEL_EXHAUSTED_MESSAGE);
    assert_eq!(engine.realm().vm.fuel, 0);
    engine.realm_mut().vm.reset_fuel(u64::MAX);
    assert_eq!(
        engine
            .eval_script("bigFail[0] + ',' + bigFail[1]")
            .expect("bigFail untouched"),
        "0,73"
    );

    engine.realm_mut().vm.reset_fuel(100);
    assert_eq!(
        engine
            .eval_script("mixed.sort(cmpAsc)[199]")
            .expect("mixed fuel 100"),
        "199"
    );
    assert_eq!(engine.realm().vm.fuel, 50);
    engine.realm_mut().vm.reset_fuel(u64::MAX);
    assert_eq!(
        engine
            .eval_script("mixed[0] + ',' + mixed[1]")
            .expect("mixed sorted"),
        "0.5,1"
    );

    engine.realm_mut().vm.reset_fuel(50);
    let error = engine
        .eval_script("mixedFail.sort(cmpAsc)")
        .expect_err("mixedFail fuel 50");
    assert_eq!(error.message, FUEL_EXHAUSTED_MESSAGE);
    assert_eq!(engine.realm().vm.fuel, 0);
    engine.realm_mut().vm.reset_fuel(u64::MAX);
    assert_eq!(
        engine
            .eval_script("mixedFail[0] + ',' + mixedFail[1]")
            .expect("mixedFail untouched"),
        "0.5,73"
    );

    engine.realm_mut().vm.reset_fuel(100);
    assert_eq!(
        engine
            .eval_script("nanArr.sort(nanCmp)[0]")
            .expect("nan fuel 100"),
        "3"
    );
    assert_eq!(engine.realm().vm.fuel, 97);
    assert_eq!(engine.realm().vm.work_remainder, 0);
    engine.realm_mut().vm.reset_fuel(u64::MAX);
    assert_eq!(
        engine.eval_script("nanArr.join()").expect("nan order"),
        "3,NaN,1,2"
    );

    engine.realm_mut().vm.reset_fuel(100);
    assert_eq!(
        engine
            .eval_script("strArr.sort(cmpAsc); 0")
            .expect("str sort"),
        "0"
    );
    engine.realm_mut().vm.reset_fuel(u64::MAX);
    assert_eq!(
        engine.eval_script("strArr.join()").expect("str join"),
        "0,1,2,3"
    );
    assert_eq!(engine.realm().vm.work_remainder, 0);
    assert_eq!(engine.realm().vm.heap.miscounted(), []);
}
