// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `concat` of plain arrays. The general path asks each argument whether it spreads and the
//! array for its constructor, which costs more than joining a few elements.

use core::iter::once;

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::builtins::R;
use crate::builtins::{MAX_DENSE_ARRAY_LEN, elements_from_owned};
use crate::heap::{ElementsKind, ObjHeader, ObjectKind};
use crate::value::{ShapeId, Value};
use crate::vm::{Vm, plain_object};

use super::SYMBOL_CONCAT_SPREADABLE;
use super::generic::{array_concat_is_default, array_species_is_default};

const SPREADABLE: Atom = Atom::from_symbol(SYMBOL_CONCAT_SPREADABLE);

static EMPTY_ELEMENTS: ElementsKind = ElementsKind::Empty;

enum Part<'a> {
    One(Value),
    All(&'a ElementsKind),
}

/// Joins `this` and `args`, or returns `None` when one of them is unusual. The caller keeps
/// them alive, and with them every element of the result.
pub(super) fn concat_plain(vm: &mut Vm, this: Value, args: &[Value]) -> Option<R<Value>> {
    if !this.is_object() || !array_concat_is_default(vm) {
        return None;
    }
    if let Some(id) = this.as_object()
        && vm.heap.elements_of(id).is_none()
    {
        vm.heap.materialize_cell_elements(id);
    }
    for &item in args {
        if let Some(id) = item.as_object()
            && vm.heap.elements_of(id).is_none()
        {
            vm.heap.materialize_cell_elements(id);
        }
    }
    if let [other] = args
        && let Some(result) = concat_two_arrays(vm, this, *other)
    {
        return Some(result);
    }
    let mut parts: SmallVec<[Part<'_>; 8]> = SmallVec::new();
    let mut length = 0usize;
    let mut integers = true;
    for item in once(this).chain(args.iter().copied()) {
        let part = part(vm, item)?;
        match &part {
            Part::One(value) => {
                length += 1;
                integers &= value.is_i32();
            }
            Part::All(kind) => {
                length += kind.len() as usize;
                integers &= matches!(
                    kind,
                    ElementsKind::PackedI32(_)
                        | ElementsKind::InlineI32 { .. }
                        | ElementsKind::Empty
                );
            }
        }
        parts.push(part);
    }
    if length > MAX_DENSE_ARRAY_LEN as usize {
        return None;
    }
    let kind = if length == 0 {
        ElementsKind::Empty
    } else if integers {
        let mut joined = Vec::with_capacity(length);
        for part in &parts {
            match part {
                Part::One(value) => joined.extend(value.as_i32()),
                Part::All(ElementsKind::PackedI32(data)) => joined.extend_from_slice(data),
                Part::All(ElementsKind::InlineI32 { len, data }) => {
                    joined.extend_from_slice(ElementsKind::inline_i32_slice(*len, data));
                }
                Part::All(_) => {}
            }
        }
        ElementsKind::PackedI32(joined)
    } else {
        let mut joined = Vec::with_capacity(length);
        for part in &parts {
            match part {
                Part::One(value) => joined.push(*value),
                Part::All(kind) => kind.append_to(&mut joined),
            }
        }
        elements_from_owned(joined)
    };
    drop(parts);
    if let Err(err) = vm.charge_work(length as u64) {
        return Some(Err(err));
    }
    if matches!(
        kind,
        ElementsKind::PackedValues(_) | ElementsKind::InlineValue(_)
    ) {
        let base = vm.enter_roots();
        vm.root_temp(this);
        super::root_args(vm, args);
        let out = super::array_from_kind(vm, kind);
        vm.exit_roots(base);
        Some(out)
    } else {
        Some(super::array_from_kind(vm, kind))
    }
}

/// What `item` adds to the result. An array counts only with all its elements, because a
/// missing one leaves a hole or is inherited.
fn part(vm: &Vm, item: Value) -> Option<Part<'_>> {
    let Some(id) = item.as_object() else {
        return Some(Part::One(item));
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Ordinary {
        let whole =
            plain_object::read(vm, id, SPREADABLE)?.is_none_or(|value| value.is_undefined());
        return whole.then_some(Part::One(item));
    }
    let plain = header.kind == ObjectKind::Array
        && header.shape == ShapeId::DENSE_ARRAY
        && header.proto == vm.intrinsics.array_proto;
    if !plain {
        return None;
    }
    if header.cell_elem_tag() != 0 {
        return None;
    }
    let Some(elements) = header.elements else {
        return Some(Part::All(&EMPTY_ELEMENTS));
    };
    let kind = vm.heap.elements.get(elements)?;
    match kind {
        ElementsKind::Sparse(_) => None,
        ElementsKind::PackedValues(data) if data.iter().any(|value| value.is_empty()) => None,
        _ => Some(Part::All(kind)),
    }
}

#[inline]
fn plain_slice_bound(value: Value, len: u32, default: u32) -> Option<u32> {
    if value.is_undefined() {
        return Some(default);
    }
    let index = value.as_i32()?;
    Some(if index < 0 {
        (i64::from(len) + i64::from(index)).max(0) as u32
    } else {
        (index as u32).min(len)
    })
}

/// Only accepts `i32`/`undefined` bounds and hole-free dense arrays, so user conversions or
/// prototype index lookups cannot run on this path.
pub(super) fn slice_plain(vm: &mut Vm, this: Value, args: &[Value]) -> Option<R<Value>> {
    let id = this.as_object()?;
    let header = vm.heap.header(id);
    if header.cell_elem_tag() != 0 {
        return None;
    }
    if header.kind != ObjectKind::Array
        || header.shape != ShapeId::DENSE_ARRAY
        || header.proto != vm.intrinsics.array_proto
        || !array_species_is_default(vm)
    {
        return None;
    }
    let start_arg = args.first().copied().unwrap_or(Value::UNDEFINED);
    let end_arg = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let (sliced, work) = {
        let kind = match header.elements {
            Some(elements) => vm.heap.elements.get(elements)?,
            None => &EMPTY_ELEMENTS,
        };
        if matches!(kind, ElementsKind::Sparse(_)) {
            return None;
        }
        let len = kind.len();
        let start = plain_slice_bound(start_arg, len, 0)?;
        let end = plain_slice_bound(end_arg, len, len)?;
        let lo = start as usize;
        let hi = (end as usize).max(lo);
        match kind {
            ElementsKind::Empty => (ElementsKind::Empty, 0),
            ElementsKind::PackedI32(data) => {
                let sliced = if lo == hi {
                    ElementsKind::Empty
                } else {
                    ElementsKind::PackedI32(data[lo..hi].to_vec())
                };
                (sliced, (hi - lo) as u64)
            }
            ElementsKind::PackedF64(data) => {
                let sliced = if lo == hi {
                    ElementsKind::Empty
                } else {
                    ElementsKind::PackedF64(data[lo..hi].to_vec())
                };
                (sliced, (hi - lo) as u64)
            }
            ElementsKind::PackedValues(data) => {
                if data[lo..hi].iter().any(|value| value.is_empty()) {
                    return None;
                }
                let sliced = if lo == hi {
                    ElementsKind::Empty
                } else {
                    ElementsKind::PackedValues(data[lo..hi].to_vec())
                };
                (sliced, (hi - lo) as u64)
            }
            ElementsKind::InlineI32 { len, data } => {
                let slice = &ElementsKind::inline_i32_slice(*len, data)[lo..hi];
                if slice.is_empty() {
                    (ElementsKind::Empty, 0)
                } else {
                    let mut out = [0; 3];
                    out[..slice.len()].copy_from_slice(slice);
                    let sliced = ElementsKind::InlineI32 {
                        len: slice.len() as u8,
                        data: out,
                    };
                    (sliced, slice.len() as u64)
                }
            }
            ElementsKind::InlineValue(v) => {
                if lo == hi {
                    (ElementsKind::Empty, 0)
                } else {
                    (ElementsKind::InlineValue(*v), 1)
                }
            }
            ElementsKind::Sparse(_) => unreachable!(),
        }
    };
    if let Err(err) = vm.charge_work(work) {
        return Some(Err(err));
    }
    if matches!(
        sliced,
        ElementsKind::PackedValues(_) | ElementsKind::InlineValue(_)
    ) {
        let base = vm.enter_roots();
        vm.root_temp(this);
        let out = super::array_from_kind(vm, sliced);
        vm.exit_roots(base);
        Some(out)
    } else {
        Some(super::array_from_kind(vm, sliced))
    }
}

fn plain_array_header(vm: &Vm, value: Value) -> Option<ObjHeader> {
    let id = value.as_object()?;
    let header = vm.heap.header(id);
    (header.kind == ObjectKind::Array
        && header.shape == ShapeId::DENSE_ARRAY
        && header.proto == vm.intrinsics.array_proto)
        .then_some(header)
}

fn join_i32(left: &[i32], right: &[i32], len: usize) -> ElementsKind {
    let mut out = Vec::with_capacity(len);
    out.extend_from_slice(left);
    out.extend_from_slice(right);
    ElementsKind::PackedI32(out)
}

fn join_f64(left: &[f64], right: &[f64], len: usize) -> ElementsKind {
    let mut out = Vec::with_capacity(len);
    out.extend_from_slice(left);
    out.extend_from_slice(right);
    ElementsKind::PackedF64(out)
}

fn join_values(left: &[Value], right: &[Value], len: usize) -> Option<ElementsKind> {
    if left
        .iter()
        .chain(right.iter())
        .any(|value| value.is_empty())
    {
        return None;
    }
    let mut out = Vec::with_capacity(len);
    out.extend_from_slice(left);
    out.extend_from_slice(right);
    Some(ElementsKind::PackedValues(out))
}

fn join_two_kinds(lk: &ElementsKind, rk: &ElementsKind, len: usize) -> Option<ElementsKind> {
    Some(match (lk, rk) {
        (ElementsKind::Empty, ElementsKind::Empty) => ElementsKind::Empty,
        (ElementsKind::PackedI32(a), ElementsKind::PackedI32(b)) => join_i32(a, b, len),
        (ElementsKind::PackedI32(a), ElementsKind::Empty) => join_i32(a, &[], len),
        (ElementsKind::Empty, ElementsKind::PackedI32(b)) => join_i32(&[], b, len),
        (ElementsKind::PackedF64(a), ElementsKind::PackedF64(b)) => join_f64(a, b, len),
        (ElementsKind::PackedF64(a), ElementsKind::Empty) => join_f64(a, &[], len),
        (ElementsKind::Empty, ElementsKind::PackedF64(b)) => join_f64(&[], b, len),
        (ElementsKind::PackedValues(a), ElementsKind::PackedValues(b)) => join_values(a, b, len)?,
        (ElementsKind::PackedValues(a), ElementsKind::Empty) => join_values(a, &[], len)?,
        (ElementsKind::Empty, ElementsKind::PackedValues(b)) => join_values(&[], b, len)?,
        _ => return None,
    })
}

fn concat_two_arrays(vm: &mut Vm, this: Value, other: Value) -> Option<R<Value>> {
    let lh = plain_array_header(vm, this)?;
    let rh = plain_array_header(vm, other)?;
    if lh.cell_elem_tag() != 0 || rh.cell_elem_tag() != 0 {
        return None;
    }
    let (kind, len) = {
        let lk = match lh.elements {
            Some(elements) => vm.heap.elements.get(elements)?,
            None => &EMPTY_ELEMENTS,
        };
        let rk = match rh.elements {
            Some(elements) => vm.heap.elements.get(elements)?,
            None => &EMPTY_ELEMENTS,
        };
        let len = u64::from(lk.len()) + u64::from(rk.len());
        if len > u64::from(MAX_DENSE_ARRAY_LEN) {
            return None;
        }
        let len = len as usize;
        (join_two_kinds(lk, rk, len)?, len)
    };
    if let Err(err) = vm.charge_work(len as u64) {
        return Some(Err(err));
    }
    if matches!(
        kind,
        ElementsKind::PackedValues(_) | ElementsKind::InlineValue(_)
    ) {
        let base = vm.enter_roots();
        vm.root_temp(this);
        vm.root_temp(other);
        let out = super::array_from_kind(vm, kind);
        vm.exit_roots(base);
        Some(out)
    } else {
        Some(super::array_from_kind(vm, kind))
    }
}

#[cfg(test)]
mod tests {
    use crate::counters::{Event, total};

    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn plain_arrays_join_in_every_representation() {
        for (source, expected) in [
            ("[1, 2].concat([3, 4])", "[1,2,3,4]"),
            ("[1].concat(2, [], [3, 4], 5)", "[1,2,3,4,5]"),
            ("[1, 2].concat([0.5], [3])", "[1,2,0.5,3]"),
            (
                "[1].concat('a', [null, true], 'b')",
                "[1,\"a\",null,true,\"b\"]",
            ),
            ("[].concat()", "[]"),
            ("[].concat([], [])", "[]"),
            (
                "[].concat([[1], 2], { length: 1, 0: 9 })",
                "[[1],2,{\"0\":9,\"length\":1}]",
            ),
            ("[1].concat([, 2])", "[1,null,2]"),
            ("[].concat.call({ a: 1 }, [2])", "[{\"a\":1},2]"),
            ("[].concat.call('ab', 1).length", "2"),
        ] {
            assert_eq!(
                eval(&format!("JSON.stringify({source})")),
                expected,
                "{source}"
            );
        }
        let source = "const a = [1, 2], b = a.concat(); b.push(3); b[0] = 'x'; \
            const c = b.concat([4]); c[1] = {}; [a, b, c.length, 1 in [1].concat([, 2])].join(';')";
        assert_eq!(eval(source), "1,2;x,2,3;4;false");
    }

    #[test]
    fn pages_can_change_how_arrays_are_joined() {
        for (setup, expected) in [
            ("", "1,2,3,4|4|true"),
            ("b[Symbol.isConcatSpreadable] = false;", "1,2,3,4|3|true"),
            (
                "Array.prototype[Symbol.isConcatSpreadable] = false;",
                "1,2,3,4|2|true",
            ),
            (
                "Object.prototype[Symbol.isConcatSpreadable] = false;",
                "1,2,3,4|2|true",
            ),
            (
                "Object.defineProperty(b, 1, { get: () => 'got' });",
                "1,2,3,got|4|true",
            ),
            (
                "a.constructor = { [Symbol.species]: null };",
                "1,2,3,4|4|true",
            ),
            (
                "a.constructor = { [Symbol.species]: Sub };",
                "1,2,3,4|4|false",
            ),
            (
                "Array.prototype.constructor = { [Symbol.species]: Sub };",
                "1,2,3,4|4|false",
            ),
            ("a = Sub.from(a);", "1,2,3,4|4|false"),
            ("b = Sub.from(b);", "1,2,3,4|4|true"),
            ("Array.prototype[1] = 'up'; delete b[1];", "1,2,3,up|4|true"),
        ] {
            let source = format!(
                "let a = [1, 2], b = [3, 4]; class Sub extends Array {{}} {setup} \
                 const joined = a.concat(b); \
                 [joined.join(), joined.length, joined.constructor !== Sub \
                     && Object.getPrototypeOf(joined) === Array.prototype].join('|')"
            );
            assert_eq!(eval(&source), expected, "{setup}");
        }
        let spread = "const like = { length: 2, 0: 'a', 1: 'b', [Symbol.isConcatSpreadable]: true \
        }; \
            [].concat(like, new Proxy([1, 2], {}), Object.freeze([3])).join()";
        assert_eq!(eval(spread), "a,b,1,2,3");
    }

    #[test]
    fn joining_plain_arrays_looks_up_one_name() {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                "function join(n) { for (let i = 0; i < n; i++) [i, 2].concat([3], 4) } join(3)",
            )
            .expect("setup");
        let before = total(Event::Intern);
        engine.eval_script("join(100)").expect("join");
        assert!(total(Event::Intern) - before < 150);
    }

    #[test]
    fn slice_plain_and_edge_cases() {
        let source = "
            const i = [1, 2, 3, 4], f = [1.5, 2.5, 3.5], v = ['a', { x: 1 }, true, null], e = [];
            [
              i.slice().join(), i.slice(1).join(), i.slice(1, 3).join(),
              i.slice(-2).join(), i.slice(-10, -1).join(), i.slice(3, 1).length,
              i.slice(1, undefined).join(), i.slice(undefined, 2).join(),
              f.slice(1).join(),
              v.slice(1, 3).length + ':' + v.slice(1, 3)[0].x + ':' + v.slice(1, 3)[1],
              e.slice(0, 1).length,
            ].join('|')
        ";
        assert_eq!(
            eval(source),
            "1,2,3,4|2,3,4|2,3|3,4|1,2,3|0|2,3,4|1,2|2.5,3.5|2:1:true|0"
        );
        let source = "
            const log = [], a = [1, 2, 3];
            const r1 = a.slice({ valueOf() { log.push('s'); a.push(4); return 1; } });
            [].slice({ valueOf() { log.push('e'); return 0; } });
            const h = [1, , 3], hs = h.slice(0);
            const g = [1, 2, 3];
            Object.defineProperty(g, 0, {
              configurable: true,
              get() { log.push('g0'); g[1] = 20; return 10; },
            });
            const gs = g.slice(0, 2);
            const p = new Proxy([5, 6, 7], {
              get(t, k, r) { if (k === '1') log.push('p1'); return Reflect.get(t, k, r); },
            });
            const ps = p.slice(1);
            let nullErr = '';
            try { Array.prototype.slice.call(null); } catch (err) { nullErr = err.name; }
            const strS = Array.prototype.slice.call('abc', 1).join('');
            [
              r1.join(), a.length, hs.length, 1 in hs, hs[2],
              gs.join(), ps.join(), nullErr, strS, log.join(','),
            ].join('|')
        ";
        assert_eq!(
            eval(source),
            "2,3|4|3|false|3|10,20|6,7|TypeError|bc|s,e,g0,p1"
        );
    }

    #[test]
    fn array_species_and_protocol_mutations_invalidate_cached_checks() {
        let case_a = "
            class Sub extends Array {}
            const a = [1, 2, 3], b = [4, 5];
            const warm = a.slice(1).length + a.concat(b).length;
            Object.defineProperty(Array, Symbol.species, { value: Sub, configurable: true });
            const s = a.slice(1), c = a.concat(b);
            [warm, s instanceof Sub, s.join(), c instanceof Sub, c.join()].join('|')
        ";
        assert_eq!(eval(case_a), "7|true|2,3|true|1,2,3,4,5");
        let case_b = "
            const log = [], a = [1, 2];
            a.slice(0); a.concat([3]);
            Object.defineProperty(Array, Symbol.species, {
              configurable: true,
              get() { log.push('sp'); return Array; },
            });
            const s = a.slice(1), c = a.concat([3]);
            [s.join(), c.join(), log.join(',')].join('|')
        ";
        assert_eq!(eval(case_b), "2|1,2,3|sp,sp");
        let case_c = "
            class Sub extends Array {}
            const a = [1, 2];
            a.slice(0); a.concat([3]);
            delete Array[Symbol.species];
            Function.prototype[Symbol.species] = Sub;
            const s = a.slice(1), c = a.concat([3]);
            [s instanceof Sub, s.join(), c instanceof Sub, c.join()].join('|')
        ";
        assert_eq!(eval(case_c), "true|2|true|1,2,3");
        let case_d = "
            const a = [1, 2];
            a.slice(0);
            Object.defineProperty(Array, Symbol.species, { value: null, configurable: true });
            const ok = Array.isArray(a.slice(1)) && Array.isArray(a.concat([3]));
            Object.defineProperty(Array, Symbol.species, { value: 42, configurable: true });
            let sErr = '', cErr = '';
            try { a.slice(1); } catch (e) { sErr = e.name; }
            try { a.concat([3]); } catch (e) { cErr = e.name; }
            [ok, sErr, cErr].join('|')
        ";
        assert_eq!(eval(case_d), "true|TypeError|TypeError");
        let case_e = "
            class Sub extends Array {}
            const a = [1, 2], b = [3, 4];
            const warm = a.slice(1).join() + ':' + a.concat(b).join();
            const f = [1.5, 2.5].concat([3.5]).join();
            const v = ['x'].concat(['y', 'z']).join();
            const h = [1, , 3].concat([4, , 6]);
            const g = [1, 2];
            Object.defineProperty(g, 0, {
              configurable: true,
              get() { g[1] = 9; return 8; },
            });
            const gc = g.concat([3]).join();
            Array.prototype.constructor = Sub;
            const cs = a.slice(1) instanceof Sub;
            Array.prototype.constructor = Array;
            Array.prototype[Symbol.isConcatSpreadable] = false;
            const ns = a.concat(b).length;
            [warm, f, v, h.length, 1 in h, 4 in h, gc, cs, ns].join('|')
        ";
        assert_eq!(
            eval(case_e),
            "2:1,2,3,4|1.5,2.5,3.5|x,y,z|6|false|false|8,9,3|true|2"
        );
    }
}
