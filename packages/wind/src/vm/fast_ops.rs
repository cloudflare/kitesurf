// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Checks that let the interpreter loop finish common operations without a slow call.

use crate::heap::{
    ElementsKind, FLAG_EXTENSIBLE, FLAG_IS_PROTO, FLAG_SHARED_ELEMENTS, ObjHeader, ObjectKind,
};
use crate::value::{ElementsId, ObjectId, ShapeId, Value};

use super::{Vm, ops};

impl Vm {
    /// Checks the cached plain-array epoch and prototype pointer for a hole write.
    /// Kept `#[inline(always)]` with direct arguments so `run_u32` never materializes a closure.
    #[inline(always)]
    pub(crate) fn plain_array_hole_clear(
        cells: &[[u64; 2]],
        shapes: &crate::shape::ShapeTable,
        proto_cache: &super::ic::ProtoCache,
        intrinsics: &crate::realm::Intrinsics,
        id: ObjectId,
    ) -> bool {
        let Some(array_proto) = intrinsics.array_proto else {
            return false;
        };
        let proto = cells
            .get(id.raw() as usize)
            .map_or(0, |cell| (cell[0] >> 32) as u32);
        proto == array_proto.raw()
            && proto_cache.is_plain_array_epoch(shapes.global_proto_epoch() as u32)
    }
}

/// Overwrites an existing array element, or fills a hole when the standard array prototype
/// chain is verified index-free. Appends, prototypes and shared lists take the full path.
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
    vm.overwrite_or_fill_array_slot(id, elements, index, value)?;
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
    let header = vm.heap.header(id);
    if !is_plain_array(header) {
        return None;
    }
    let elements = header.elements?;
    if !super::ic::inherits_no_index_at(vm, header.proto, index) {
        return None;
    }
    vm.heap.elements.fill_or_append(elements, index, value)
}

/// Does what `push` does with one value, and returns the new length. Everything that is not a
/// plain array, or that a prototype could interfere with, is left to the function itself.
#[inline]
pub(super) fn push_array_element(vm: &mut Vm, id: ObjectId, value: Value) -> Option<u32> {
    let header = vm.heap.header(id);
    let elements = header.elements?;
    if !is_plain_array(header) || !super::ic::inherits_no_index_push(vm, header.proto, elements) {
        return None;
    }
    vm.heap.elements.push_one(elements, value)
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
    if header.kind != ObjectKind::Ordinary {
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
    let mut kind = vm.heap.elements.get_mut_to_pop(header.elements?)?;
    match &mut *kind {
        ElementsKind::PackedI32(data) => data.pop().map(Value::from_i32),
        ElementsKind::PackedF64(data) => data.pop().map(Value::from_f64),
        ElementsKind::PackedValues(data) if !data.last()?.is_empty() => data.pop(),
        _ => None,
    }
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
    fn hole_writes_match_v8_under_prototype_and_receiver_guards() {
        let source = r#"(() => {
            const warm = () => {
                const w = new Array(4);
                for (let i = 0; i < 4; i++) w[i] = i;
                return w;
            };
            const out = [];
            warm();
            const a = new Array(6);
            a[0] = 7;
            a[1] = 3.5;
            a[2] = "hi";
            a[3] = { n: 9 };
            a[4] = undefined;
            a[5] = null;
            delete a[1];
            a[1] = 3.5;
            out.push("A:" + [
                a[0], a[1], a[2], a[3].n, String(a[4]), String(a[5]), a[1] === 3.5,
            ].join(","));
            let bLog = "";
            Object.defineProperty(Array.prototype, 0, {
                set(v) { bLog += v + "/"; },
                configurable: true,
            });
            const b1 = new Array(2);
            b1[0] = "s1";
            const b2 = new Array(2);
            (() => { "use strict"; b2[0] = "s2"; })();
            const bOwn1 = Object.hasOwn(b1, 0);
            const bOwn2 = Object.hasOwn(b2, 0);
            delete Array.prototype[0];
            Array.prototype.length = 0;
            const b3 = new Array(2);
            b3[0] = "ok";
            out.push("B:" + [bOwn1, bOwn2, Object.hasOwn(b3, 0), b3[0], bLog].join(","));
            let cLog = "";
            Object.defineProperty(Object.prototype, 1, {
                set(v) { cLog += v + "/"; },
                configurable: true,
            });
            const c1 = new Array(2);
            c1[0] = "x";
            c1[1] = "y";
            const cOut = [Object.hasOwn(c1, 0), Object.hasOwn(c1, 1), c1[0], cLog];
            delete Object.prototype[1];
            out.push("C:" + cOut.join(","));
            Object.defineProperty(Array.prototype, 0, {
                value: "aro",
                writable: false,
                configurable: true,
            });
            const d1 = new Array(2);
            d1[0] = "x";
            const d1Own = Object.hasOwn(d1, 0);
            const d1Val = d1[0];
            let d1Err = "none";
            try {
                (() => { "use strict"; const d = new Array(2); d[0] = "x"; })();
            } catch (e) {
                d1Err = e.name;
            }
            delete Array.prototype[0];
            Array.prototype.length = 0;
            Object.defineProperty(Object.prototype, 1, {
                value: "oro",
                writable: false,
                configurable: true,
            });
            const d2 = new Array(2);
            d2[1] = "x";
            const d2Own = Object.hasOwn(d2, 1);
            const d2Val = d2[1];
            let d2Err = "none";
            try {
                (() => { "use strict"; const d = new Array(2); d[1] = "x"; })();
            } catch (e) {
                d2Err = e.name;
            }
            delete Object.prototype[1];
            out.push("D:" + [d1Own, d1Val, d1Err, d2Own, d2Val, d2Err].join(","));
            Array.prototype.push("p0", "p1");
            const e1 = new Array(2);
            e1[0] = "own0";
            out.push("E:" + [
                Object.hasOwn(e1, 0), e1[0], Object.hasOwn(e1, 1), e1[1], Array.prototype[0],
            ].join(","));
            Array.prototype.length = 0;
            let spLog = "";
            Object.setPrototypeOf(Array.prototype, Object.defineProperty({}, 0, {
                set(v) { spLog += v + "/"; },
                configurable: true,
            }));
            const f1 = new Array(2);
            f1[0] = "set";
            const fOwn = Object.hasOwn(f1, 0);
            Object.setPrototypeOf(Array.prototype, Object.prototype);
            out.push("F:" + [fOwn, spLog].join(","));
            let gLog = "";
            class Sub extends Array {}
            Object.defineProperty(Sub.prototype, 0, {
                set(v) { gLog += v + "/"; },
                configurable: true,
            });
            const g1 = new Sub(2);
            g1[0] = "sub";
            const g2 = new Array(2);
            Object.setPrototypeOf(g2, null);
            g2[0] = "np";
            out.push("G:" + [
                Object.hasOwn(g1, 0), gLog, Object.hasOwn(g2, 0), g2[0],
            ].join(","));
            const h = [];
            for (const make of [Object.preventExtensions, Object.seal, Object.freeze]) {
                const ha = make(new Array(2));
                ha[0] = "sloppy";
                h.push(Object.hasOwn(ha, 0));
                let err = "none";
                try {
                    (() => {
                        "use strict";
                        const hb = make(new Array(2));
                        hb[0] = "strict";
                    })();
                } catch (e) {
                    err = e.name;
                }
                h.push(err);
            }
            out.push("H:" + h.join(","));
            const k1 = Object.keys({ a: 1, b: 2, c: 3 });
            const k2 = Object.keys({ a: 1, b: 2, c: 3 });
            delete k1[1];
            k1[1] = "z";
            const s1 = "x,y,z".split(",");
            const s2 = "x,y,z".split(",");
            delete s1[0];
            s1[0] = "w";
            out.push("I:" + [k1.join(), k2.join(), s1.join(), s2.join()].join(";"));
            const base = new Array(2);
            const child = Object.create(base);
            const read = () => child[0];
            const jSeen = [String(read()), String(read())];
            base[0] = 77;
            jSeen.push(read());
            out.push("J:" + jSeen.join(","));
            return out.join("|");
        })()"#;
        assert_eq!(
            eval(source),
            "A:7,3.5,hi,9,undefined,null,true|B:false,false,true,ok,s1/s2/\
             |C:true,false,x,y/|D:false,aro,TypeError,false,oro,TypeError\
             |E:true,own0,false,p1,p0|F:false,set/|G:false,sub/,true,np\
             |H:false,TypeError,false,TypeError,false,TypeError\
             |I:a,z,c;a,b,c;w,y,z;x,y,z|J:undefined,undefined,77"
        );
    }

    #[test]
    fn hole_writes_match_v8_with_frozen_prototypes() {
        let f1 = eval(
            r#"(() => {
                const warm = () => {
                    const w = new Array(4);
                    for (let i = 0; i < 4; i++) w[i] = i;
                    return w;
                };
                warm();
                Object.freeze(Array.prototype);
                const a = new Array(2);
                (() => { "use strict"; a[0] = 42; })();
                return "F1:" + [Object.hasOwn(a, 0), a[0], a.length].join(",");
            })()"#,
        );
        assert_eq!(f1, "F1:true,42,2");
        let f2 = eval(
            r#"(() => {
                const warm = () => {
                    const w = new Array(4);
                    for (let i = 0; i < 4; i++) w[i] = i;
                    return w;
                };
                warm();
                Array.prototype.push("p0");
                Object.freeze(Array.prototype);
                const a = new Array(2);
                a[0] = 42;
                let strictErr = "none";
                try {
                    (() => { "use strict"; const b = new Array(2); b[0] = 42; })();
                } catch (e) {
                    strictErr = e.name;
                }
                return "F2:" + [Object.hasOwn(a, 0), a[0], strictErr].join(",");
            })()"#,
        );
        assert_eq!(f2, "F2:false,p0,TypeError");
        let f3 = eval(
            r#"(() => {
                const warm = () => {
                    const w = new Array(4);
                    for (let i = 0; i < 4; i++) w[i] = i;
                    return w;
                };
                warm();
                Object.prototype[0] = "o0";
                Object.freeze(Object.prototype);
                const a = new Array(2);
                a[0] = 42;
                let strictErr = "none";
                try {
                    (() => { "use strict"; const b = new Array(2); b[0] = 42; })();
                } catch (e) {
                    strictErr = e.name;
                }
                return "F3:" + [Object.hasOwn(a, 0), a[0], strictErr].join(",");
            })()"#,
        );
        assert_eq!(f3, "F3:false,o0,TypeError");
    }

    #[test]
    fn hole_writes_rewarm_after_gc_and_keep_young_values_alive() {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                "(() => { const w = new Array(4); for (let i = 0; i < 4; i++) w[i] = i; })(); \
                 var aged = new Array(4); aged[0] = { n: 10 }; 0",
            )
            .expect("setup");
        if !cfg!(feature = "gc_zeal") {
            let vm = &engine.realm().vm;
            assert!(
                vm.proto_cache
                    .is_plain_array_epoch(vm.heap.shapes.global_proto_epoch() as u32)
            );
        }
        let stats = engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        if stats.objects_freed > 0 {
            let vm = &engine.realm().vm;
            assert!(
                !vm.proto_cache
                    .is_plain_array_epoch(vm.heap.shapes.global_proto_epoch() as u32)
            );
        }
        engine
            .eval_script("aged[1] = { n: 20 }; aged[2] = { n: 30 }; aged[3] = { n: 40 }; 0")
            .expect("fill");
        if !cfg!(feature = "gc_zeal") {
            let vm = &engine.realm().vm;
            assert!(
                vm.proto_cache
                    .is_plain_array_epoch(vm.heap.shapes.global_proto_epoch() as u32)
            );
        }
        engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
        assert_eq!(
            engine
                .eval_script("[aged[0].n, aged[1].n, aged[2].n, aged[3].n].join()")
                .expect("read"),
            "10,20,30,40"
        );
        assert_eq!(engine.realm().vm.heap.miscounted(), []);
    }
}
