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
use crate::heap::{ElementsKind, ObjectKind};
use crate::value::{ElementsId, ShapeId, Value};
use crate::vm::{Vm, new_array, plain_object};

use super::SYMBOL_CONCAT_SPREADABLE;
use super::generic::{array_concat_is_default, array_species_is_default, slice_source_elements};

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
        let out = new_array(vm, kind);
        vm.exit_roots(base);
        Some(Ok(out))
    } else {
        Some(Ok(new_array(vm, kind)))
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

#[inline(always)]
fn pack_i32_slice(slice: &[i32]) -> ElementsKind {
    match slice {
        [] => ElementsKind::Empty,
        [a] => ElementsKind::InlineI32 {
            len: 1,
            data: [*a, 0, 0],
        },
        [a, b] => ElementsKind::InlineI32 {
            len: 2,
            data: [*a, *b, 0],
        },
        [a, b, c] => ElementsKind::InlineI32 {
            len: 3,
            data: [*a, *b, *c],
        },
        _ => ElementsKind::PackedI32(slice.to_vec()),
    }
}

#[inline(always)]
fn pack_value_slice(slice: &[Value]) -> ElementsKind {
    match slice {
        [] => ElementsKind::Empty,
        [value] => ElementsKind::InlineValue(*value),
        _ => ElementsKind::PackedValues(slice.to_vec()),
    }
}

#[inline(always)]
pub(super) fn plain_array_elements(vm: &Vm, value: Value) -> Option<Option<ElementsId>> {
    let id = value.as_object()?;
    let proto = vm.intrinsics.array_proto?;
    let (word0, word1, word3) = vm.heap.array_header_words(id)?;
    let plain = ((word3 >> 16) & 0xFF) == ObjectKind::Array as u64
        && word0 as u32 == ShapeId::DENSE_ARRAY.0
        && (word0 >> 32) as u32 == proto.raw();
    plain.then(|| ElementsId::from_raw(word1 as u32))
}

#[inline(always)]
fn slice_kind(
    kind: &ElementsKind,
    start_arg: Value,
    end_arg: Value,
) -> Option<(ElementsKind, u64)> {
    if matches!(kind, ElementsKind::Sparse(_)) {
        return None;
    }
    let len = kind.len();
    let start = plain_slice_bound(start_arg, len, 0)?;
    let end = plain_slice_bound(end_arg, len, len)?;
    let lo = start as usize;
    let hi = (end as usize).max(lo);
    match kind {
        ElementsKind::Empty => Some((ElementsKind::Empty, 0)),
        ElementsKind::PackedI32(data) => Some((pack_i32_slice(&data[lo..hi]), (hi - lo) as u64)),
        ElementsKind::InlineI32 { len, data } => {
            let sub = &ElementsKind::inline_i32_slice(*len, data)[lo..hi];
            Some((pack_i32_slice(sub), sub.len() as u64))
        }
        ElementsKind::PackedF64(data) => {
            let sliced = if lo == hi {
                ElementsKind::Empty
            } else {
                ElementsKind::PackedF64(data[lo..hi].to_vec())
            };
            Some((sliced, (hi - lo) as u64))
        }
        ElementsKind::PackedValues(data) => {
            let sub = &data[lo..hi];
            if sub.iter().any(|value| value.is_empty()) {
                return None;
            }
            Some((pack_value_slice(sub), sub.len() as u64))
        }
        ElementsKind::InlineValue(v) => {
            if lo == hi {
                Some((ElementsKind::Empty, 0))
            } else {
                Some((ElementsKind::InlineValue(*v), 1))
            }
        }
        ElementsKind::Sparse(_) => unreachable!(),
    }
}

#[inline(always)]
fn join_i32(left: &[i32], right: &[i32], len: usize) -> ElementsKind {
    if len == 0 {
        return ElementsKind::Empty;
    }
    if len <= 3 {
        let mut data = [0i32; 3];
        for (at, &v) in left.iter().chain(right.iter()).enumerate() {
            if let Some(slot) = data.get_mut(at) {
                *slot = v;
            }
        }
        return ElementsKind::InlineI32 {
            len: len as u8,
            data,
        };
    }
    let mut out = Vec::with_capacity(len);
    out.extend_from_slice(left);
    out.extend_from_slice(right);
    ElementsKind::PackedI32(out)
}

#[inline(always)]
fn join_f64(left: &[f64], right: &[f64], len: usize) -> ElementsKind {
    if len == 0 {
        return ElementsKind::Empty;
    }
    let mut out = Vec::with_capacity(len);
    out.extend_from_slice(left);
    out.extend_from_slice(right);
    ElementsKind::PackedF64(out)
}

#[inline(always)]
fn join_values(left: &[Value], right: &[Value], len: usize) -> Option<ElementsKind> {
    if len == 0 {
        return Some(ElementsKind::Empty);
    }
    if left
        .iter()
        .chain(right.iter())
        .any(|value| value.is_empty())
    {
        return None;
    }
    if let ([v], []) | ([], [v]) = (left, right) {
        return Some(ElementsKind::InlineValue(*v));
    }
    let mut out = Vec::with_capacity(len);
    out.extend_from_slice(left);
    out.extend_from_slice(right);
    Some(ElementsKind::PackedValues(out))
}

#[inline(always)]
fn as_i32_slice(kind: &ElementsKind) -> Option<&[i32]> {
    match kind {
        ElementsKind::Empty => Some(&[]),
        ElementsKind::PackedI32(data) => Some(data),
        ElementsKind::InlineI32 { len, data } => Some(ElementsKind::inline_i32_slice(*len, data)),
        _ => None,
    }
}

#[inline(always)]
fn as_value_slice(kind: &ElementsKind) -> Option<&[Value]> {
    match kind {
        ElementsKind::Empty => Some(&[]),
        ElementsKind::PackedValues(data) => Some(data),
        ElementsKind::InlineValue(v) => Some(core::slice::from_ref(v)),
        _ => None,
    }
}

#[inline(always)]
fn join_two_kinds(lk: &ElementsKind, rk: &ElementsKind, len: usize) -> Option<ElementsKind> {
    if matches!((lk, rk), (ElementsKind::Empty, ElementsKind::Empty)) {
        return Some(ElementsKind::Empty);
    }
    if let (Some(a), Some(b)) = (as_i32_slice(lk), as_i32_slice(rk)) {
        return Some(join_i32(a, b, len));
    }
    if let (Some(a), Some(b)) = (as_value_slice(lk), as_value_slice(rk)) {
        return join_values(a, b, len);
    }
    match (lk, rk) {
        (ElementsKind::PackedF64(a), ElementsKind::PackedF64(b)) => Some(join_f64(a, b, len)),
        (ElementsKind::PackedF64(a), ElementsKind::Empty) => Some(join_f64(a, &[], len)),
        (ElementsKind::Empty, ElementsKind::PackedF64(b)) => Some(join_f64(&[], b, len)),
        _ => None,
    }
}

#[cfg(not(feature = "gc_zeal"))]
#[inline(always)]
fn charge_work_ok(vm: &mut Vm, units: u64) -> bool {
    let fuel = vm.fuel;
    if units == 0 || fuel == u64::MAX {
        return true;
    }
    let total = vm.work_remainder.saturating_add(units);
    let steps = total / crate::vm::NATIVE_WORK_PER_STEP;
    if fuel > steps {
        vm.work_remainder = total % crate::vm::NATIVE_WORK_PER_STEP;
        vm.fuel = fuel - steps;
        return true;
    }
    charge_work_exhaust(vm, units)
}

#[cfg(not(feature = "gc_zeal"))]
#[cold]
#[inline(never)]
fn charge_work_exhaust(vm: &mut Vm, units: u64) -> bool {
    vm.charge_work(units).is_ok()
}

#[inline(never)]
fn slice_fast(vm: &mut Vm, this: Value, start_arg: Value, end_arg: Value) -> Value {
    let Some(elements) = slice_source_elements(vm, this) else {
        return Value::EMPTY;
    };
    if !array_species_is_default(vm) {
        return Value::EMPTY;
    }
    #[cfg(not(feature = "gc_zeal"))]
    if let Some(id) = elements
        && let Some(out) = slice_i32_fast(vm, id, start_arg, end_arg)
    {
        return out;
    }
    slice_fast_other(vm, this, elements, start_arg, end_arg)
}

#[inline(never)]
fn slice_fast_other(
    vm: &mut Vm,
    this: Value,
    elements: Option<ElementsId>,
    start_arg: Value,
    end_arg: Value,
) -> Value {
    let kind = match elements {
        Some(id) => match vm.heap.elements.get(id) {
            Some(kind) => kind,
            None => return Value::EMPTY,
        },
        None => &EMPTY_ELEMENTS,
    };
    let Some((sliced, work)) = slice_kind(kind, start_arg, end_arg) else {
        return Value::EMPTY;
    };
    if vm.fuel != u64::MAX && vm.charge_work(work).is_err() {
        return Value::EMPTY;
    }
    if matches!(
        sliced,
        ElementsKind::PackedValues(_) | ElementsKind::InlineValue(_)
    ) {
        let base = vm.enter_roots();
        vm.root_temp(this);
        let out = new_array(vm, sliced);
        vm.exit_roots(base);
        out
    } else {
        new_array(vm, sliced)
    }
}

#[cfg(not(feature = "gc_zeal"))]
fn slice_i32_fast(vm: &mut Vm, id: ElementsId, start_arg: Value, end_arg: Value) -> Option<Value> {
    let len = {
        let kind = vm.heap.elements.get(id)?;
        match kind {
            ElementsKind::PackedI32(_) | ElementsKind::InlineI32 { .. } => kind.len(),
            _ => return None,
        }
    };
    let Some(start) = plain_slice_bound(start_arg, len, 0) else {
        return Some(Value::EMPTY);
    };
    let Some(end) = plain_slice_bound(end_arg, len, len) else {
        return Some(Value::EMPTY);
    };
    let lo = start as usize;
    let hi = (end as usize).max(lo);
    let count = hi - lo;
    if !charge_work_ok(vm, count as u64) {
        return Some(Value::EMPTY);
    }
    let elem_raw = if count == 0 {
        0
    } else if count <= 3 {
        let (d0, d1, d2) = {
            let Some(kind) = vm.heap.elements.get(id) else {
                return Some(Value::EMPTY);
            };
            let slice = match kind {
                ElementsKind::PackedI32(data) => data.as_slice(),
                ElementsKind::InlineI32 { len, data } => ElementsKind::inline_i32_slice(*len, data),
                _ => return Some(Value::EMPTY),
            };
            let Some(sub) = slice.get(lo..hi) else {
                return Some(Value::EMPTY);
            };
            (
                sub.first().copied().unwrap_or(0),
                sub.get(1).copied().unwrap_or(0),
                sub.get(2).copied().unwrap_or(0),
            )
        };
        vm.heap.alloc_inline_i32_slot(count as u8, d0, d1, d2)
    } else {
        vm.heap.alloc_sliced_i32_slot(id, lo, hi)
    };
    Some(
        vm.heap
            .alloc_dense_array_cell_raw(elem_raw, vm.intrinsics.array_proto),
    )
}

#[inline(never)]
fn concat_fast(vm: &mut Vm, this: Value, other: Value, argc: u8) -> Value {
    if argc != 1 || !this.is_object() || !array_concat_is_default(vm) {
        return Value::EMPTY;
    }
    let (Some(le), Some(re)) = (
        plain_array_elements(vm, this),
        plain_array_elements(vm, other),
    ) else {
        return Value::EMPTY;
    };
    #[cfg(not(feature = "gc_zeal"))]
    if let (Some(le_id), Some(re_id)) = (le, re)
        && let Some(out) = concat_i32_fast(vm, le_id, re_id)
    {
        return out;
    }
    concat_fast_other(vm, this, other, le, re)
}

#[inline(never)]
fn concat_fast_other(
    vm: &mut Vm,
    this: Value,
    other: Value,
    le: Option<ElementsId>,
    re: Option<ElementsId>,
) -> Value {
    let lk = match le {
        Some(id) => match vm.heap.elements.get(id) {
            Some(kind) => kind,
            None => return Value::EMPTY,
        },
        None => &EMPTY_ELEMENTS,
    };
    let rk = match re {
        Some(id) => match vm.heap.elements.get(id) {
            Some(kind) => kind,
            None => return Value::EMPTY,
        },
        None => &EMPTY_ELEMENTS,
    };
    let len = u64::from(lk.len()) + u64::from(rk.len());
    if len > u64::from(MAX_DENSE_ARRAY_LEN) {
        return Value::EMPTY;
    }
    let Some(kind) = join_two_kinds(lk, rk, len as usize) else {
        return Value::EMPTY;
    };
    if vm.fuel != u64::MAX && vm.charge_work(len).is_err() {
        return Value::EMPTY;
    }
    if matches!(
        kind,
        ElementsKind::PackedValues(_) | ElementsKind::InlineValue(_)
    ) {
        let base = vm.enter_roots();
        vm.root_temp(this);
        vm.root_temp(other);
        let out = new_array(vm, kind);
        vm.exit_roots(base);
        out
    } else {
        new_array(vm, kind)
    }
}

#[cfg(not(feature = "gc_zeal"))]
fn concat_i32_fast(vm: &mut Vm, left_id: ElementsId, right_id: ElementsId) -> Option<Value> {
    let total = {
        let lk = vm.heap.elements.get(left_id)?;
        let rk = vm.heap.elements.get(right_id)?;
        let left = match lk {
            ElementsKind::PackedI32(data) => data.len(),
            ElementsKind::InlineI32 { len, .. } => usize::from(*len),
            _ => return None,
        };
        let right = match rk {
            ElementsKind::PackedI32(data) => data.len(),
            ElementsKind::InlineI32 { len, .. } => usize::from(*len),
            _ => return None,
        };
        left + right
    };
    if total == 0 || total > MAX_DENSE_ARRAY_LEN as usize {
        return None;
    }
    if !charge_work_ok(vm, total as u64) {
        return Some(Value::EMPTY);
    }
    Some(
        vm.heap
            .concat_i32_arrays(left_id, right_id, vm.intrinsics.array_proto),
    )
}

/// Direct shortcut entry for plain `Array.prototype.slice` and single-arg `concat`.
/// Returns `Value::EMPTY` on any exotic array, hole, or fuel exhaustion for full fallback.
#[inline(never)]
pub(crate) fn array_copy_shortcut(
    vm: &mut Vm,
    is_slice: bool,
    argc: u8,
    this: Value,
    first: Value,
    second: Value,
) -> u64 {
    let value = if is_slice {
        slice_fast(vm, this, first, second)
    } else {
        concat_fast(vm, this, first, argc)
    };
    value.to_bits()
}

/// Only accepts `i32`/`undefined` bounds and hole-free dense arrays, so user conversions or
/// prototype index lookups cannot run on this path.
pub(super) fn slice_plain(vm: &mut Vm, this: Value, args: &[Value]) -> Option<R<Value>> {
    let start_arg = args.first().copied().unwrap_or(Value::UNDEFINED);
    let end_arg = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let had_fuel = vm.fuel > 0;
    let out = Value(array_copy_shortcut(vm, true, 2, this, start_arg, end_arg));
    if !out.is_empty() {
        return Some(Ok(out));
    }
    if had_fuel && vm.fuel == 0 {
        return Some(Err(vm.exhaust_fuel()));
    }
    None
}

fn concat_two_arrays(vm: &mut Vm, this: Value, other: Value) -> Option<R<Value>> {
    let had_fuel = vm.fuel > 0;
    let out = Value(array_copy_shortcut(
        vm,
        false,
        1,
        this,
        other,
        Value::UNDEFINED,
    ));
    if !out.is_empty() {
        return Some(Ok(out));
    }
    if had_fuel && vm.fuel == 0 {
        return Some(Err(vm.exhaust_fuel()));
    }
    None
}

#[cfg(test)]
mod tests {
    use crate::counters::{Event, total};
    use crate::heap::ElementsKind;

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

    #[test]
    fn slice_and_concat_shortcuts_skip_builtin_calls_and_pack_inline() {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                "var a = [1, 2, 3, 4], b = [5, 6], s = ['a', 'b', 'c'], \
                 e = [1, 2, 3, 4]; e.length = 0;",
            )
            .expect("setup");
        let s3 = engine
            .eval_value("a.slice(1)")
            .expect("s3")
            .as_object()
            .expect("obj");
        let s3_id = engine.realm().vm.heap.elements_of(s3).expect("elems");
        assert!(matches!(
            engine.realm().vm.heap.elements.get(s3_id),
            Some(ElementsKind::InlineI32 {
                len: 3,
                data: [2, 3, 4]
            })
        ));
        let s1 = engine
            .eval_value("a.slice(2, 3)")
            .expect("s1")
            .as_object()
            .expect("obj");
        let s1_id = engine.realm().vm.heap.elements_of(s1).expect("elems");
        assert!(matches!(
            engine.realm().vm.heap.elements.get(s1_id),
            Some(ElementsKind::InlineI32 {
                len: 1,
                data: [3, 0, 0]
            })
        ));
        let sv = engine
            .eval_value("s.slice(1, 2)")
            .expect("sv")
            .as_object()
            .expect("obj");
        let sv_id = engine.realm().vm.heap.elements_of(sv).expect("elems");
        assert!(matches!(
            engine.realm().vm.heap.elements.get(sv_id),
            Some(ElementsKind::InlineValue(_))
        ));
        let c3 = engine
            .eval_value("[1, 2].concat([3])")
            .expect("c3")
            .as_object()
            .expect("obj");
        let c3_id = engine.realm().vm.heap.elements_of(c3).expect("elems");
        assert!(matches!(
            engine.realm().vm.heap.elements.get(c3_id),
            Some(ElementsKind::InlineI32 {
                len: 3,
                data: [1, 2, 3]
            })
        ));
        let cv = engine
            .eval_value("['a'].concat([])")
            .expect("cv")
            .as_object()
            .expect("obj");
        let cv_id = engine.realm().vm.heap.elements_of(cv).expect("elems");
        assert!(matches!(
            engine.realm().vm.heap.elements.get(cv_id),
            Some(ElementsKind::InlineValue(_))
        ));
        let ce = engine
            .eval_value("e.concat([])")
            .expect("ce")
            .as_object()
            .expect("obj");
        assert_eq!(engine.realm().vm.heap.elements_of(ce), None);
        if !cfg!(feature = "gc_zeal") {
            let before = total(Event::BuiltinCall);
            let sum = engine
                .eval_script(
                    "(function() { let n = 0; for (let i = 0; i < 20; i++) { \
                     n += a.slice(1).length + a.concat(b).length + s.slice(1, 2).length \
                          + [1, 2].concat([3]).length + ['a'].concat([]).length; \
                     } return n; })()",
                )
                .expect("loop");
            assert_eq!(sum, "280");
            assert_eq!(total(Event::BuiltinCall) - before, 0);
        }
    }

    #[test]
    fn slice_and_concat_shortcut_fallbacks_and_fuel() {
        let source = r#"(function() {
            const r1 = [1, 2, 3, 4].slice(1, 3, 99).join();
            const r2 = [1, 2, 3, 4].slice(-3, -1).join();
            const r3 = [1, 2, 3, 4].slice(3, 1).length;
            const sh1 = "a,b,c".split(",");
            const sh2 = "a,b,c".split(",");
            const shS = sh1.slice(1);
            shS[0] = "Z";
            const shC = sh1.concat(["d"]);
            shC[0] = "W";
            const kObj = { a: 1, b: 2 };
            const k1 = Object.keys(kObj);
            const k2 = Object.keys(kObj);
            const kS = k1.slice(0, 1);
            kS[0] = "Q";
            const emptyFromPacked = [1, 2, 3, 4];
            emptyFromPacked.length = 0;
            const emptyConcat = emptyFromPacked.concat([]);
            const outHole = [, "a", "b"].slice(1);
            Array.prototype[0] = "P0";
            const inHole = [, "a", "b"].slice(0, 2);
            delete Array.prototype[0];
            const inl = [
                [1, 2].concat([3]).join(),
                [1, 2].concat([3, 4]).join(),
                [1].concat([2, 3]).join(),
                ["a"].concat(["b"]).join(),
                ["a"].concat([]).join(),
                [].concat(["a"]).join(),
                ["a"].slice(0).join(),
                ["a"].slice(1).length,
                [1, 2, 3].slice(1, 2).join(),
            ].join(";");
            const origSlice = Array.prototype.slice;
            const origConcat = Array.prototype.concat;
            Array.prototype.slice = function() { return "custom-s"; };
            Array.prototype.concat = function() { return "custom-c"; };
            const custom = [1, 2].slice(0) + ":" + [1, 2].concat([3]);
            Array.prototype.slice = origSlice;
            Array.prototype.concat = origConcat;
            return [
                r1, r2, r3,
                sh1.join(), sh2.join(), shS.join(), shC.join(),
                k1.join(), k2.join(), kS.join(),
                emptyConcat.length, outHole.join(), inHole.join(),
                inl, custom,
            ].join("|");
        })()"#;
        assert_eq!(
            eval(source),
            "2,3|2,3|0|a,b,c|a,b,c|Z,c|W,b,c,d|a,b|a,b|Q|0|a,b|P0,a|\
             1,2,3;1,2,3,4;1,2,3;a,b;a;a;a;0;2|custom-s:custom-c"
        );
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script("var big = []; for (var i = 0; i < 600; i++) big.push(i);")
            .expect("setup");
        engine.realm_mut().vm.reset_fuel(1);
        let slice_err = engine.eval_script("big.slice(0)").unwrap_err();
        assert_eq!(slice_err.kind, crate::error::ErrorKind::InternalError);
        assert_eq!(engine.realm().vm.fuel, 0);
        engine.realm_mut().vm.reset_fuel(1);
        let concat_err = engine.eval_script("big.concat(big)").unwrap_err();
        assert_eq!(concat_err.kind, crate::error::ErrorKind::InternalError);
        assert_eq!(engine.realm().vm.fuel, 0);
    }
}
