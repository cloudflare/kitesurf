// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Checks that let the interpreter loop finish common operations without a slow call.

use crate::heap::{
    ElementsKind, FLAG_EXTENSIBLE, FLAG_IS_PROTO, FLAG_SHARED_ELEMENTS, ObjHeader, ObjectKind,
};
use crate::value::{ElementsId, ObjectId, ShapeId, Value};

use super::{Vm, ops};

/// Overwrites an existing array element. Holes, appends and prototypes return `None`: they
/// can reach a setter, change the length or invalidate a cache, which needs the full path.
#[inline(always)]
pub(super) fn overwrite_array_element(
    vm: &mut Vm,
    id: ObjectId,
    header_word: u64,
    elements: u32,
    index: u32,
    value: Value,
) -> Option<bool> {
    let checked = u64::from(FLAG_EXTENSIBLE | FLAG_IS_PROTO | FLAG_SHARED_ELEMENTS);
    let (shape, _, _) = vm.heap.shape_aux_cap_of(id);
    if shape != ShapeId::DENSE_ARRAY || header_word & checked != u64::from(FLAG_EXTENSIBLE) {
        return None;
    }
    let elements = ElementsId::from_raw(elements)?;
    vm.heap.elements.overwrite(elements, index, value)?;
    Some(true)
}

/// Writes an element at or below an array's length, including holes and appends, in one pass.
/// Writes past the length or blocked by a prototype index fall back to the full path.
#[inline(never)]
pub(super) fn append_array_element(
    vm: &mut Vm,
    id: ObjectId,
    index: u32,
    value: Value,
) -> Option<bool> {
    let expected = vm.heap.shapes.plain_array_word0();
    let (word0, word1, word3) = vm.heap.array_header_words(id)?;
    if !is_plain_array_word3(word3) {
        return None;
    }
    let Some(elements) = ElementsId::from_raw(word1 as u32) else {
        return append_first_element(vm, id, word0, expected, index, value);
    };
    if word0 != expected && !append_proto_clear(vm, word0, index) {
        return None;
    }
    vm.heap.elements.fill_or_append(elements, index, value)
}

#[cold]
#[inline(never)]
fn append_proto_clear(vm: &mut Vm, word0: u64, index: u32) -> bool {
    if ShapeId(word0 as u32) != ShapeId::DENSE_ARRAY {
        return false;
    }
    let proto = ObjectId::from_raw((word0 >> 32) as u32);
    super::ic::inherits_no_index_at(vm, proto, index)
}

/// Does what `push` does with one value, and returns the new length or `Value::EMPTY`.
/// Non-plain arrays or unverified prototype chains fall back without mutating anything.
#[inline(always)]
pub(super) fn push_array_element(vm: &mut Vm, id: ObjectId, value: Value) -> Value {
    let expected = vm.heap.shapes.plain_array_word0();
    let Some((word0, word1, word3)) = vm.heap.array_header_words(id) else {
        return Value::EMPTY;
    };
    if !is_plain_array_word3(word3) {
        return Value::EMPTY;
    }
    let Some(elements) = ElementsId::from_raw(word1 as u32) else {
        return push_first_element(vm, id, word0, expected, value);
    };
    if word0 != expected {
        return push_array_element_slow(vm, word0, elements, value);
    }
    vm.heap.elements.push_one(elements, value)
}

#[cold]
#[inline(never)]
fn push_array_element_slow(vm: &mut Vm, word0: u64, elements: ElementsId, value: Value) -> Value {
    if ShapeId(word0 as u32) != ShapeId::DENSE_ARRAY {
        return Value::EMPTY;
    }
    let proto = ObjectId::from_raw((word0 >> 32) as u32);
    if !super::ic::inherits_no_index_push(vm, proto, elements) {
        return Value::EMPTY;
    }
    vm.heap.elements.push_one(elements, value)
}

#[cold]
#[inline(never)]
fn append_first_element(
    vm: &mut Vm,
    id: ObjectId,
    word0: u64,
    expected: u64,
    index: u32,
    value: Value,
) -> Option<bool> {
    if index != 0 || (word0 != expected && !append_proto_clear(vm, word0, 0)) {
        return None;
    }
    vm.heap.attach_first_element(id, value);
    Some(true)
}

#[cold]
#[inline(never)]
fn push_first_element(vm: &mut Vm, id: ObjectId, word0: u64, expected: u64, value: Value) -> Value {
    if word0 != expected && !append_proto_clear(vm, word0, 0) {
        return Value::EMPTY;
    }
    vm.heap.attach_first_element(id, value);
    Value::from_i32(1)
}

/// Writes an element of an object that has no other properties, as maps with numbers for keys do.
/// Only a new one asks the prototypes, where a setter or a read-only index can be in the way.
#[inline(never)]
pub(super) fn set_lone_element(
    vm: &mut Vm,
    id: ObjectId,
    elements: ElementsId,
    index: u32,
    value: Value,
) -> Option<bool> {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary || header.flags & FLAG_IS_PROTO != 0 {
        return None;
    }
    let current = vm.heap.elements.get_elem(elements, index);
    let exists = current.is_some_and(|value| !value.is_empty());
    if !exists && !super::ic::inherits_no_index_at(vm, header.proto, index) {
        return None;
    }
    Some(vm.heap.elements.set_elem(elements, index, value))
}

/// Removes the last element as `pop` does. The prototypes decide what a hole reads as, so that
/// is left to the function itself, like an array that is empty or protected.
pub(super) fn pop_array_element(vm: &mut Vm, id: ObjectId) -> Option<Value> {
    let header = vm.heap.header(id);
    if !is_plain_array(header) {
        return None;
    }
    let Some(elements) = header.elements else {
        return Some(Value::UNDEFINED);
    };
    let mut kind = vm.heap.elements.get_mut_to_pop(elements)?;
    match &mut *kind {
        ElementsKind::PackedI32(data) => data.pop().map(Value::from_i32),
        ElementsKind::PackedF64(data) => data.pop().map(Value::from_f64),
        ElementsKind::PackedValues(data) if !data.last()?.is_empty() => data.pop(),
        ElementsKind::InlineI32 { len, data } => {
            let count = usize::from(*len);
            let value = *data.get(count.checked_sub(1)?)?;
            if count == 1 {
                *kind = ElementsKind::Empty;
            } else {
                *len = (count - 1) as u8;
            }
            Some(Value::from_i32(value))
        }
        ElementsKind::InlineValue(value) => {
            let value = *value;
            *kind = ElementsKind::Empty;
            Some(value)
        }
        _ => None,
    }
}

/// Whether header `word3` marks an extensible non-prototype dense array.
/// A list shared with other arrays has to be copied first, so such an array is not plain.
#[inline(always)]
fn is_plain_array_word3(word3: u64) -> bool {
    let flags = FLAG_EXTENSIBLE | FLAG_IS_PROTO | FLAG_SHARED_ELEMENTS;
    let checked = u64::from(flags) | (0xFF << 16);
    let want = u64::from(FLAG_EXTENSIBLE) | (u64::from(ObjectKind::Array as u8) << 16);
    word3 & checked == want
}

/// Whether elements can come and go without any other effect. Freezing and sealing also make
/// an array inextensible, and a protected `length` gives it another shape.
#[inline(always)]
fn is_plain_array(header: ObjHeader) -> bool {
    let checked = FLAG_EXTENSIBLE | FLAG_IS_PROTO | FLAG_SHARED_ELEMENTS;
    header.kind == ObjectKind::Array
        && header.shape == ShapeId::DENSE_ARRAY
        && header.flags & checked == FLAG_EXTENSIBLE
}

/// Scanners read text one character at a time. Every ASCII character has a permanent string,
/// so such a read only looks it up, and the rest takes the full path.
#[inline(always)]
pub(super) fn string_char(vm: &Vm, text: Value, key: Value) -> Option<Value> {
    let id = text.as_string()?;
    let index = super::ic::element_value_to_index(vm, key)?;
    let id = vm.heap.strings.ascii_char(id, index)?;
    Some(Value::from_string(id))
}

/// Compares with `==` when neither operand needs a conversion.
#[inline(always)]
pub(super) fn loose_eq_fast(vm: &Vm, left: Value, right: Value) -> Option<bool> {
    if Value::both_i32(left, right) {
        return Some(left.to_bits() == right.to_bits());
    }
    if left.is_loosely_nullish() || right.is_loosely_nullish() {
        return Some(left.is_loosely_nullish() && right.is_loosely_nullish());
    }
    if left.is_object() && right.is_object() {
        return Some(ops::strict_eq_value(vm, left, right));
    }
    if let Some(a) = left.as_f64()
        && let Some(b) = right.as_f64()
    {
        return Some(a == b);
    }
    None
}

/// Finishes `==` for non-object, non-BigInt primitives that `loose_eq_fast` left out,
/// returning `None` when fuel accounting or coercion needs the full path.
#[inline(never)]
pub(super) fn loose_eq_prim(vm: &Vm, left: Value, right: Value) -> Option<bool> {
    if left.to_bits() == right.to_bits() && !left.is_f64() {
        return Some(true);
    }
    if let (Some(a), Some(b)) = (left.as_string(), right.as_string()) {
        if !a.is_gc_managed() && !b.is_gc_managed() {
            return Some(false);
        }
        if vm.fuel != u64::MAX
            && a.is_gc_managed()
            && b.is_gc_managed()
            && ops::string_compare_work(vm.heap.strings.len(a), vm.heap.strings.len(b)) > 0
        {
            return None;
        }
        return Some(vm.heap.strings.same_text(a, b));
    }
    if left.is_object() || right.is_object() || left.is_bigint() || right.is_bigint() {
        return None;
    }
    if left.is_symbol() || right.is_symbol() {
        return Some(left.to_bits() == right.to_bits());
    }
    let to_num = |value: Value| -> Option<f64> {
        if let Some(n) = value.as_f64() {
            Some(n)
        } else if let Some(b) = value.as_bool() {
            Some(if b { 1.0 } else { 0.0 })
        } else {
            let id = value.as_string()?;
            Some(
                vm.heap
                    .strings
                    .with_text(id, crate::builtins::number_ops::string_to_number),
            )
        }
    };
    Some(to_num(left)? == to_num(right)?)
}

#[cfg(test)]
mod tests {
    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn array_elements_are_overwritten_in_every_representation() {
        let source = "function put(a, i, v) { a[i] = v; return a } \
            const ints = [1, 2, 3], floats = [1.5, 2.5], mixed = ['a', {}, null]; \
            put(ints, 1, 9); put(ints, 2, 0.5); put(ints, 0, 'x'); \
            put(floats, 0, 7); put(floats, 1, NaN); put(floats, 1, undefined); \
            put(mixed, 0, 'b'); put(mixed, 1, 2); put(mixed, 3, 'end'); \
            [ints.join(), floats.join(), mixed.join(), mixed.length].join('|')";
        assert_eq!(eval(source), "x,9,0.5|7,|b,2,,end|4");
    }

    #[test]
    fn protected_array_elements_still_take_the_full_path() {
        for (setup, expected) in [
            ("const a = Object.freeze([1, 2]);", "1"),
            ("const a = Object.seal([1, 2]);", "5"),
            (
                "const a = [1, 2]; Object.defineProperty(a, 0, { writable: false });",
                "1",
            ),
            (
                "const a = [1, 2]; Object.defineProperty(a, 0, { get: () => 8, set() {} });",
                "8",
            ),
            ("const a = Object.preventExtensions([1, 2]);", "5"),
        ] {
            let source = format!("{setup} for (let i = 0; i < 3; i++) a[0] = 5; String(a[0])");
            assert_eq!(eval(&source), expected, "{setup}");
        }
        let hole = "let seen = 0; const proto = Object.create(Array.prototype, \
            { 0: { set() { seen++ }, configurable: true } }); \
            const a = Object.setPrototypeOf([, 1], proto); \
            for (let i = 0; i < 3; i++) a[0] = 5; [seen, Object.hasOwn(a, 0)].join()";
        assert_eq!(eval(hole), "3,false");
    }

    #[test]
    fn writes_to_an_array_prototype_reach_cached_readers() {
        let source = "const base = [1], child = Object.create(base); \
            const read = () => child[0]; const seen = [read(), read()]; \
            base[0] = 2; seen.push(read()); base[0] = 3; seen.push(read()); seen.join()";
        assert_eq!(eval(source), "1,1,2,3");
    }

    #[test]
    fn push_one_tracks_representations_prototypes_and_gc() {
        let reps = "(() => {
            const a = [], b = [], c = [], d = [];
            for (let i = 0; i < 20; i++) a.push(i);
            b.push(-0); b.push(1.5); b.push(2);
            c.push(1); c.push(2.5); c.push('x');
            d.push('k'); d.push(null); d.push({ v: 9 });
            return [a.length, a[0], a[19], Object.is(b[0], -0), b[1], b[2],
                c.join(), d[0], String(d[1]), d[2].v].join('|');
        })()";
        assert_eq!(eval(reps), "20|0|19|true|1.5|2|1,2.5,x|k|null|9");

        let proto = "(() => {
            const warm = [];
            for (let i = 0; i < 5; i++) warm.push(i);
            Array.prototype.push(99);
            const seen = [];
            Object.defineProperty(Array.prototype, 1, {
                set(v) { seen.push(v) },
                configurable: true,
            });
            const a = [];
            a.push('first');
            a.push('second');
            delete Array.prototype[1];
            Array.prototype.length = 0;
            return [a.length, a[0], Object.hasOwn(a, 1), seen.join()].join('|');
        })()";
        assert_eq!(eval(proto), "2|first|false|second");

        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                "var objs = []; for (let i = 0; i < 4; i++) objs.push({ n: i }); \
                 var nums = []; for (let i = 0; i < 20; i++) nums.push(i); \
                 var flts = []; for (let i = 0; i < 20; i++) flts.push(i + 0.5); 0",
            )
            .expect("setup");
        engine.eval_script("objs.push({ n: 4 }); 0").expect("grow");
        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        engine
            .eval_script("objs.push({ n: 5 }); objs.push({ n: 6 }); 0")
            .expect("push young");
        engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
        assert_eq!(
            engine
                .eval_script("objs.map((o) => o.n).join()")
                .expect("read"),
            "0,1,2,3,4,5,6"
        );
        assert_eq!(engine.realm().vm.heap.miscounted(), []);
    }

    #[test]
    fn loose_equality_matches_the_full_comparison() {
        let source = "const o = {}, p = {}; const v = [0, -0, 1, NaN, 1.5, '', '1', null, \
                undefined, false, true, 1n, o, p, [1]]; \
            let out = ''; for (const a of v) { for (const b of v) \
                out += (a == b ? 1 : 0) + ((a != b) === !(a == b) ? '' : '!'); out += ' ' } out";
        let expected = "110001000100000 110001000100000 001000100011001 000000000000000 \
            000010000000000 110001000100000 001000100011001 000000011000000 000000011000000 \
            110001000100000 001000100011001 001000100011001 000000000000100 000000000000010 \
            001000100011001 ";
        assert_eq!(eval(source), expected);
    }
    #[test]
    fn fill_or_append_tracks_holes_appends_prototypes_and_gc() {
        let dense = "(() => {
            const h = new Array(4);
            for (let i = 0; i < 4; i++) h[i] = i * 10;
            h[4] = 40;
            const empty = [];
            for (let i = 0; i < 10; i++) empty[i] = i;
            empty[10] = 10.5;
            empty[11] = 'end';
            const promo = [1, 2];
            promo[0] = 1.5;
            promo[1] = 's';
            const gap = [1];
            gap[3] = 9;
            const huge = new Array(2000000);
            huge[7] = 77;
            huge[2000000] = 88;
            return [
                h.join(),
                h.length,
                empty.length,
                empty[0],
                empty[10],
                empty[11],
                promo.join(),
                gap.length,
                1 in gap,
                gap[3],
                huge.length,
                huge[7],
                huge[2000000],
            ].join('|');
        })()";
        assert_eq!(
            eval(dense),
            "0,10,20,30,40|5|12|0|10.5|end|1.5,s|4|false|9|2000001|77|88"
        );

        let proto = "(() => {
            const warm = new Array(4);
            for (let i = 0; i < 4; i++) warm[i] = i;
            let seen = '';
            Object.defineProperty(Array.prototype, 1, {
                set(v) { seen = seen ? seen + ',' + v : v; },
                configurable: true,
            });
            Object.defineProperty(Array.prototype, 2, {
                value: 'ro',
                writable: false,
                configurable: true,
            });
            const a = new Array(4);
            a[0] = 'ok';
            a[1] = 'hit';
            a[2] = 'blocked';
            const b = ['b0'];
            b[1] = 'app';
            let strictErr = 'none';
            try {
                (function () {
                    'use strict';
                    const c = new Array(4);
                    c[2] = 'fail';
                })();
            } catch (e) {
                strictErr = e.name;
            }
            const own = [10, 20, 30];
            own[1] = 'overwrite-own';
            const blockedRead = a[2];
            delete Array.prototype[1];
            delete Array.prototype[2];
            return [
                a[0],
                Object.hasOwn(a, 1),
                Object.hasOwn(a, 2),
                blockedRead,
                Object.hasOwn(b, 1),
                seen,
                strictErr,
                own[1],
            ].join('|');
        })()";
        assert_eq!(
            eval(proto),
            "ok|false|false|ro|false|hit,app|TypeError|overwrite-own"
        );

        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                "var holes = new Array(4); holes[0] = { n: 0 }; \
                 var grew = []; grew[0] = { n: 10 }; \
                 var promoted = [1, 2]; promoted[0] = { n: 20 }; 0",
            )
            .expect("setup");
        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        engine
            .eval_script(
                "holes[2] = { n: 2 }; holes[3] = { n: 3 }; \
                 grew[1] = { n: 11 }; grew[2] = { n: 12 }; 0",
            )
            .expect("fill and append young");
        engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
        assert_eq!(
            engine
                .eval_script(
                    "[holes[0].n, holes[2].n, holes[3].n, grew[0].n, grew[1].n, grew[2].n, \
                     promoted[0].n].join()"
                )
                .expect("read"),
            "0,2,3,10,11,12,20"
        );
        assert_eq!(engine.realm().vm.heap.miscounted(), []);
    }

    #[test]
    fn loose_eq_prim_and_typeof_value_match_v8() {
        let source = r#"
            function eq(a, b) { return a == b; }
            function neq(a, b) { return a != b; }
            var s1 = "hel" + "lo", s2 = "hello", s3 = "world";
            var sym1 = Symbol("a"), sym2 = Symbol("a");
            var eqs = [
                eq(s1, s2), eq(s1, s3), neq(s1, s3),
                eq(true, true), eq(true, false), eq(true, 1), eq(false, 0), eq(false, -0),
                eq(true, "1"), eq(false, ""), eq(false, " "), eq(true, "true"),
                eq(0, ""), eq(1, "1"), eq(NaN, NaN), eq(NaN, "NaN"),
                eq(sym1, sym1), eq(sym1, sym2), eq(sym1, "a"), eq(sym1, 0), eq(sym1, false),
                eq(1n, 1), eq(1n, "1"), eq(1n, 1n), eq(1n, 2n)
            ].map(Number).join("");
            var symObjErr = "";
            try { eq(sym1, { valueOf() { throw new TypeError("vof"); } }); }
            catch (e) { symObjErr = e.name + ":" + e.message; }
            var tVals = [undefined, null, true, 1, 1n, "a", sym1, {}, () => {}];
            var isStr = tVals.map(e => "string" == typeof e).map(Number).join("");
            var isFn = tVals.map(e => typeof e == "function").map(Number).join("");
            var notNum = tVals.map(e => typeof e != "number").map(Number).join("");
            var strictObj = tVals.map(e => "object" === typeof e).map(Number).join("");
            var strictNotSym = tVals.map(e => typeof e !== "symbol").map(Number).join("");
            var alias = (() => {
                let x = "hi";
                x = typeof x == "string";
                let y = "boolean" == typeof x;
                return [x, y].join(",");
            })();
            var undefG = [
                typeof never_declared_abc == "undefined",
                typeof never_declared_abc != "undefined"
            ].join(",");
            var side = (() => { let n = 0; let r = ("number" == typeof ++n); return [r, n].join(","); })();
            [eqs, symObjErr, isStr, isFn, notNum, strictObj, strictNotSym, alias, undefG, side].join("|")
        "#;
        assert_eq!(
            eval(source),
            "1011011111101100100001110|TypeError:vof|000001000|000000001\
             |111011111|010000010|111111011|true,true|true,false|true,1"
        );
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script("var a = 'x'.repeat(10000), b = 'x'.repeat(10000); 0")
            .expect("setup");
        engine.realm_mut().vm.reset_fuel(10);
        let error = engine
            .eval_script("var eq = (a == b); eq")
            .expect_err("fuel");
        assert_eq!(error.kind, crate::error::ErrorKind::InternalError);
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    }

    #[test]
    fn plain_array_word0_clears_on_prototype_mutations_and_recovers() {
        let mut engine = crate::Engine::new().expect("engine");
        let array_proto = engine
            .realm()
            .vm
            .intrinsics
            .array_proto
            .expect("array proto");
        let warm = |engine: &mut crate::Engine| {
            engine
                .eval_script("(() => { const w = []; for (let i = 0; i < 4; i++) w.push(i); })()")
                .expect("warm");
            if !cfg!(feature = "gc_zeal") {
                assert!(
                    engine
                        .realm()
                        .vm
                        .heap
                        .shapes
                        .is_plain_array_proto(array_proto)
                );
            }
        };
        let assert_cleared = |engine: &crate::Engine, label: &str| {
            assert!(
                !engine
                    .realm()
                    .vm
                    .heap
                    .shapes
                    .is_plain_array_proto(array_proto),
                "{label} must clear plain_array_word0"
            );
        };

        for (label, mutate, cleanup) in [
            (
                "Array.prototype[0]",
                "Array.prototype[0] = 'a0'",
                "Array.prototype.length = 0",
            ),
            (
                "Array.prototype.push",
                "Array.prototype.push('p')",
                "Array.prototype.length = 0",
            ),
            (
                "Array.prototype.unshift",
                "Array.prototype.unshift('u')",
                "Array.prototype.length = 0",
            ),
            (
                "Array.prototype.splice",
                "Array.prototype.splice(0, 0, 's')",
                "Array.prototype.length = 0",
            ),
            (
                "Array.prototype.length",
                "Array.prototype.length = 2",
                "Array.prototype.length = 0",
            ),
            (
                "defineProperty Array.prototype length",
                "Object.defineProperty(Array.prototype, 'length', { value: 2 })",
                "Array.prototype.length = 0",
            ),
            (
                "Array.prototype.fill",
                "Array.prototype.length = 2; Array.prototype.fill('f')",
                "Array.prototype.length = 0",
            ),
            (
                "Array.prototype setter",
                "Object.defineProperty(Array.prototype, 0, { set() {}, configurable: true })",
                "delete Array.prototype[0]; Array.prototype.length = 0",
            ),
            (
                "Object.prototype setter",
                "Object.defineProperty(Object.prototype, 1, { set() {}, configurable: true })",
                "delete Object.prototype[1]",
            ),
            (
                "Symbol.species Array.prototype",
                "(() => { class Sp extends Array { static get [Symbol.species]() { \
                 return function () { return Array.prototype; }; } } \
                 const s = new Sp(); s[0] = 10; s.slice(0); })()",
                "Array.prototype.length = 0",
            ),
            (
                "Object.setPrototypeOf",
                "Object.setPrototypeOf(Array.prototype, { 0: 'c' })",
                "Object.setPrototypeOf(Array.prototype, Object.prototype)",
            ),
        ] {
            warm(&mut engine);
            engine.eval_script(mutate).expect(label);
            assert_cleared(&engine, label);
            engine
                .eval_script("(() => { const probe = []; probe.push(1); probe.push(2); })()")
                .expect(label);
            assert_cleared(&engine, label);
            engine.eval_script(cleanup).expect(label);
            warm(&mut engine);
        }

        warm(&mut engine);
        engine
            .eval_script("(() => { for (let i = 0; i < 16; i++) ({ a: i }); })()")
            .expect("gc setup");
        let stats = engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        if stats.objects_freed > 0 {
            assert_cleared(&engine, "gc sweep");
        }
        warm(&mut engine);

        let mut obj_engine = crate::Engine::new().expect("engine");
        let obj_array_proto = obj_engine
            .realm()
            .vm
            .intrinsics
            .array_proto
            .expect("array proto");
        obj_engine
            .eval_script("(() => { const w = []; for (let i = 0; i < 4; i++) w.push(i); })()")
            .expect("warm obj");
        if !cfg!(feature = "gc_zeal") {
            assert!(
                obj_engine
                    .realm()
                    .vm
                    .heap
                    .shapes
                    .is_plain_array_proto(obj_array_proto)
            );
        }
        obj_engine
            .eval_script("Object.prototype[0] = 'o0'")
            .expect("obj proto elem");
        assert!(
            !obj_engine
                .realm()
                .vm
                .heap
                .shapes
                .is_plain_array_proto(obj_array_proto)
        );
        obj_engine
            .eval_script("(() => { const p = []; p.push(1); p.push(2); })()")
            .expect("obj probe");
        assert!(
            !obj_engine
                .realm()
                .vm
                .heap
                .shapes
                .is_plain_array_proto(obj_array_proto)
        );
    }

    #[test]
    fn push_and_append_match_v8_under_prototype_mutations() {
        let source = r#"
            (() => {
                const warm = () => { const w = []; for (let i = 0; i < 4; i++) w.push(i); };
                const results = [];

                warm();
                Array.prototype.length = 2;
                Array.prototype.fill("f");
                const d = [];
                d.push(1);
                const dOut = "D:" + d.length + "," + d[0] + "," + d[1];
                Array.prototype.length = 0;
                results.push(dOut);

                warm();
                let eLog = "";
                Object.prototype[0] = "o0";
                Object.defineProperty(Object.prototype, 1, {
                    set(v) { eLog += v + "/"; },
                    configurable: true,
                });
                const e1 = ["x"];
                const e1Len = e1.push("y");
                const e2 = ["x"];
                e2[1] = "z";
                const eOut = "E:" + e1Len + "," + Object.hasOwn(e1, 1) + ","
                    + Object.hasOwn(e2, 1) + "," + e2.length + "," + eLog;
                delete Object.prototype[0];
                delete Object.prototype[1];
                results.push(eOut);

                warm();
                let fLog = "";
                Object.defineProperty(Array.prototype, 0, {
                    set(v) { fLog += v + "/"; },
                    configurable: true,
                });
                const f1 = [];
                const f1Len = f1.push("hit");
                const f2 = [];
                f2[0] = "app";
                const fOut = "F:" + f1Len + "," + Object.hasOwn(f1, 0) + ","
                    + f2.length + "," + Object.hasOwn(f2, 0) + "," + fLog;
                delete Array.prototype[0];
                Array.prototype.length = 0;
                results.push(fOut);

                warm();
                Object.defineProperty(Array.prototype, 0, {
                    value: "ro",
                    writable: false,
                    configurable: true,
                });
                let gErr = "none";
                try {
                    const g1 = [];
                    g1.push(1);
                } catch (e) {
                    gErr = e.name;
                }
                delete Array.prototype[0];
                Array.prototype.length = 0;
                results.push("G:" + gErr);

                warm();
                class Sp extends Array {
                    static get [Symbol.species]() {
                        return function () { return Array.prototype; };
                    }
                }
                const sp = new Sp();
                sp[0] = 10;
                sp.slice(0);
                const hOut = "H:" + Array.prototype.length + "," + Array.prototype[0];
                Array.prototype.length = 0;
                results.push(hOut);

                warm();
                Object.setPrototypeOf(Array.prototype, { 0: "custom" });
                const iArr = [];
                const iRead = iArr[0];
                const iLen = iArr.push("own");
                Object.setPrototypeOf(Array.prototype, Object.prototype);
                results.push("I:" + iRead + "," + iLen + "," + iArr[0]);

                warm();
                const np = Object.setPrototypeOf([], null);
                const npLen = Array.prototype.push.call(np, 7);
                np[1] = 8;
                let subLog = "";
                class Sub extends Array {}
                Object.defineProperty(Sub.prototype, 0, {
                    set(v) { subLog += v + "/"; },
                    configurable: true,
                });
                const sub = new Sub();
                sub.push("s0");
                results.push("J:" + npLen + "," + np[0] + "," + np[1] + ","
                    + sub.length + "," + Object.hasOwn(sub, 0) + "," + subLog);

                return results.join("|");
            })()
        "#;
        assert_eq!(
            eval(source),
            "D:1,1,f|E:2,false,false,1,y/z/|F:1,false,0,false,hit/app/\
             |G:TypeError|H:1,10|I:custom,1,own|J:1,7,8,1,false,s0/"
        );
    }
}
