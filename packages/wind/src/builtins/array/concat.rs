// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `concat` of plain arrays. The general path asks each argument whether it spreads and the
//! array for its constructor, which costs more than joining a few elements.

use core::iter::once;
use alloc::vec::Vec;

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::builtins::R;
use crate::builtins::{MAX_DENSE_ARRAY_LEN, elements_from_owned};
use crate::heap::{DenseView, ElementsKind, ObjectKind};
use crate::value::{ElementsId, ObjectId, ShapeId, Value};
use crate::vm::{Vm, new_array, plain_object};

use super::SYMBOL_CONCAT_SPREADABLE;
use super::generic::{array_concat_is_default, array_species_is_default, slice_source_elements_other};

const SPREADABLE: Atom = Atom::from_symbol(SYMBOL_CONCAT_SPREADABLE);

static EMPTY_ELEMENTS: ElementsKind = ElementsKind::Empty;

#[derive(Clone, Copy)]
enum PlainSource {
    Empty,
    Arena(ElementsId),
    Inline(ObjectId, u32),
}

enum Part {
    One(Value),
    All(Option<ElementsId>),
    Inline(ObjectId, u32),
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
    let mut parts: SmallVec<[Part; 8]> = SmallVec::new();
    let mut length = 0u64;
    let mut integers = true;
    for item in once(this).chain(args.iter().copied()) {
        let part = part(vm, item)?;
        match &part {
            Part::One(value) => {
                length = length.saturating_add(1);
                integers &= value.is_i32();
            }
            Part::All(elements) => {
                let kind = part_kind(vm, *elements);
                length = length.saturating_add(kind.len() as u64);
                integers &= matches!(kind.as_dense(), Some(DenseView::I32(_) | DenseView::Empty));
            }
            Part::Inline(id, len) => {
                length = length.saturating_add(u64::from(*len));
                integers &= (0..*len).all(|index| vm.heap.inline_value(*id, index as u8).is_i32());
            }
        }
        if length > u64::from(MAX_DENSE_ARRAY_LEN) {
            return None;
        }
        parts.push(part);
    }
    let length = length as usize;
    let kind = if length == 0 {
        ElementsKind::Empty
    } else if integers {
        let mut joined = Vec::with_capacity(length);
        for part in &parts {
            match part {
                Part::One(value) => joined.extend(value.as_i32()),
                Part::All(elements) => {
                    if let Some(DenseView::I32(data)) = part_kind(vm, *elements).as_dense() {
                        joined.extend_from_slice(data);
                    }
                }
                Part::Inline(id, len) => {
                    for index in 0..*len {
                        joined.push(vm.heap.inline_value(*id, index as u8).as_i32_unchecked());
                    }
                }
            }
        }
        ElementsKind::PackedI32(joined)
    } else {
        let mut joined = Vec::with_capacity(length);
        for part in &parts {
            match part {
                Part::One(value) => joined.push(*value),
                Part::All(elements) => part_kind(vm, *elements).append_to(&mut joined),
                Part::Inline(id, len) => {
                    for index in 0..*len {
                        joined.push(vm.heap.inline_value(*id, index as u8));
                    }
                }
            }
        }
        elements_from_owned(joined)
    };
    drop(parts);
    if let Err(err) = vm.charge_work(length as u64) {
        return Some(Err(err));
    }
    if matches!(kind.as_dense(), Some(DenseView::Values(_))) {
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

/// The elements buffer of a part, or empty for an array without elements.
fn part_kind(vm: &Vm, elements: Option<ElementsId>) -> &ElementsKind {
    elements
        .and_then(|id| vm.heap.elements.get(id))
        .unwrap_or(&EMPTY_ELEMENTS)
}

/// What `item` adds to the result. An array counts only with all its elements, because a
/// missing one leaves a hole or is inherited.
fn part(vm: &Vm, item: Value) -> Option<Part> {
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
    if header.kind == ObjectKind::Array && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0 {
        let len = header.aux_u32;
        if (0..len).any(|index| vm.heap.inline_value(id, index as u8).is_empty()) {
            return None;
        }
        return Some(Part::Inline(id, len));
    }
    let Some(elements) = header.elements else {
        return Some(Part::All(None));
    };
    let kind = vm.heap.elements.get(elements)?;
    match kind.as_dense()? {
        DenseView::Values(data) if data.iter().any(|value| value.is_empty()) => None,
        _ => Some(Part::All(Some(elements))),
    }
}

#[inline(always)]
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
fn copy_dense_values(dense: DenseView<'_>, dst: &mut [Value]) -> Option<usize> {
    match dense {
        DenseView::Empty => Some(0),
        DenseView::I32(data) => {
            for (slot, &n) in dst.iter_mut().zip(data) {
                *slot = Value::from_i32(n);
            }
            Some(data.len())
        }
        DenseView::F64(data) => {
            for (slot, &f) in dst.iter_mut().zip(data) {
                *slot = Value::from_f64(f);
            }
            Some(data.len())
        }
        DenseView::Values(data) => {
            for (slot, &v) in dst.iter_mut().zip(data) {
                if v.is_empty() {
                    return None;
                }
                *slot = v;
            }
            Some(data.len())
        }
    }
}

#[inline(always)]
fn copy_side_values(side: SideData<'_>, dst: &mut [Value]) -> usize {
    match side {
        SideData::Empty => 0,
        SideData::Inline(items) => {
            dst[..items.len()].copy_from_slice(items);
            items.len()
        }
        SideData::Arena(kind) => kind
            .as_dense()
            .and_then(|dense| copy_dense_values(dense, dst))
            .unwrap_or(0),
    }
}

#[derive(Clone, Copy)]
enum SideData<'a> {
    Empty,
    Inline(&'a [Value]),
    Arena(&'a ElementsKind),
}

fn side_info(side: SideData<'_>) -> Option<(usize, bool, bool)> {
    match side {
        SideData::Empty => Some((0, true, true)),
        SideData::Inline(items) => {
            if items.iter().any(|value| value.is_empty()) {
                return None;
            }
            Some((
                items.len(),
                items.iter().all(|value| value.is_i32()),
                items.iter().all(|value| value.is_number()),
            ))
        }
        SideData::Arena(kind) => match kind.as_dense()? {
            DenseView::Empty => Some((0, true, true)),
            DenseView::I32(data) => Some((data.len(), true, true)),
            DenseView::F64(data) => Some((data.len(), false, true)),
            DenseView::Values(data) => {
                if data.iter().any(|value| value.is_empty()) {
                    return None;
                }
                Some((
                    data.len(),
                    data.iter().all(|value| value.is_i32()),
                    data.iter().all(|value| value.is_number()),
                ))
            }
        },
    }
}

fn extend_i32(side: SideData<'_>, out: &mut Vec<i32>) {
    match side {
        SideData::Empty => {}
        SideData::Inline(items) => {
            for &value in items {
                if let Some(int) = value.as_i32() {
                    out.push(int);
                }
            }
        }
        SideData::Arena(kind) => match kind.as_dense() {
            Some(DenseView::I32(data)) => out.extend_from_slice(data),
            Some(DenseView::Values(data)) => {
                for &value in data {
                    if let Some(int) = value.as_i32() {
                        out.push(int);
                    }
                }
            }
            _ => {}
        },
    }
}

fn extend_f64(side: SideData<'_>, out: &mut Vec<f64>) {
    match side {
        SideData::Empty => {}
        SideData::Inline(items) => {
            for &value in items {
                if let Some(number) = value.as_f64() {
                    out.push(number);
                }
            }
        }
        SideData::Arena(kind) => match kind.as_dense() {
            Some(DenseView::I32(data)) => {
                for &value in data {
                    out.push(f64::from(value));
                }
            }
            Some(DenseView::F64(data)) => out.extend_from_slice(data),
            Some(DenseView::Values(data)) => {
                for &value in data {
                    if let Some(number) = value.as_f64() {
                        out.push(number);
                    }
                }
            }
            _ => {}
        },
    }
}

fn extend_values(side: SideData<'_>, out: &mut Vec<Value>) {
    match side {
        SideData::Empty => {}
        SideData::Inline(items) => out.extend_from_slice(items),
        SideData::Arena(kind) => match kind.as_dense() {
            Some(DenseView::Empty) => {}
            Some(DenseView::I32(data)) => {
                for &value in data {
                    out.push(Value::from_i32(value));
                }
            }
            Some(DenseView::F64(data)) => {
                for &value in data {
                    out.push(Value::from_f64(value));
                }
            }
            Some(DenseView::Values(data)) => out.extend_from_slice(data),
            None => {}
        },
    }
}

#[inline(always)]
fn plain_array_source_with_proto(vm: &Vm, value: Value, proto: ObjectId) -> Option<PlainSource> {
    let id = value.as_object()?;
    let (word0, word1, word3) = vm.heap.array_header_words(id)?;
    if ((word3 >> 16) & 0xFF) != ObjectKind::Array as u64
        || word0 as u32 != ShapeId::DENSE_ARRAY.0
        || (word0 >> 32) as u32 != proto.raw()
    {
        return None;
    }
    let elements = word1 as u32;
    if elements != 0 {
        return Some(PlainSource::Arena(ElementsId::from_raw(elements)?));
    }
    if word3 & u64::from(crate::heap::FLAG_INLINE_ELEMENTS) != 0 {
        return Some(PlainSource::Inline(id, (word3 >> 32) as u32));
    }
    Some(PlainSource::Empty)
}

#[inline(always)]
fn slice_kind(
    kind: &ElementsKind,
    start_arg: Value,
    end_arg: Value,
) -> Option<(ElementsKind, u64)> {
    let dense = kind.as_dense()?;
    let len = dense.len() as u32;
    let start = plain_slice_bound(start_arg, len, 0)?;
    let end = plain_slice_bound(end_arg, len, len)?;
    let lo = start as usize;
    let hi = (end as usize).max(lo);
    match dense {
        DenseView::Empty => Some((ElementsKind::Empty, 0)),
        DenseView::I32(data) => {
            let sub = &data[lo..hi];
            Some((pack_i32_slice(sub), sub.len() as u64))
        }
        DenseView::F64(data) => {
            let sliced = if lo == hi {
                ElementsKind::Empty
            } else {
                ElementsKind::PackedF64(data[lo..hi].to_vec())
            };
            Some((sliced, (hi - lo) as u64))
        }
        DenseView::Values(data) => {
            let sub = &data[lo..hi];
            if sub.iter().any(|value| value.is_empty()) {
                return None;
            }
            Some((pack_value_slice(sub), sub.len() as u64))
        }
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
fn join_two_kinds(lk: &ElementsKind, rk: &ElementsKind, len: usize) -> Option<ElementsKind> {
    match (lk.as_dense()?, rk.as_dense()?) {
        (DenseView::Empty, DenseView::Empty) => Some(ElementsKind::Empty),
        (DenseView::I32(a), DenseView::I32(b)) => Some(join_i32(a, b, len)),
        (DenseView::I32(a), DenseView::Empty) | (DenseView::Empty, DenseView::I32(a)) => {
            Some(join_i32(a, &[], len))
        }
        (DenseView::F64(a), DenseView::F64(b)) => Some(join_f64(a, b, len)),
        (DenseView::F64(a), DenseView::Empty) | (DenseView::Empty, DenseView::F64(a)) => {
            Some(join_f64(a, &[], len))
        }
        (DenseView::Values(a), DenseView::Values(b)) => join_values(a, b, len),
        (DenseView::Values(a), DenseView::Empty) | (DenseView::Empty, DenseView::Values(a)) => {
            join_values(a, &[], len)
        }
        (DenseView::I32(a), DenseView::F64(b)) => {
            let mut out = Vec::with_capacity(len);
            out.extend(a.iter().map(|&n| f64::from(n)));
            out.extend_from_slice(b);
            Some(ElementsKind::PackedF64(out))
        }
        (DenseView::F64(a), DenseView::I32(b)) => {
            let mut out = Vec::with_capacity(len);
            out.extend_from_slice(a);
            out.extend(b.iter().map(|&n| f64::from(n)));
            Some(ElementsKind::PackedF64(out))
        }
        (DenseView::I32(a), DenseView::Values(b)) => {
            if b.iter().any(|v| v.is_empty()) {
                return None;
            }
            let mut out = Vec::with_capacity(len);
            out.extend(a.iter().map(|&n| Value::from_i32(n)));
            out.extend_from_slice(b);
            Some(ElementsKind::PackedValues(out))
        }
        (DenseView::Values(a), DenseView::I32(b)) => {
            if a.iter().any(|v| v.is_empty()) {
                return None;
            }
            let mut out = Vec::with_capacity(len);
            out.extend_from_slice(a);
            out.extend(b.iter().map(|&n| Value::from_i32(n)));
            Some(ElementsKind::PackedValues(out))
        }
        (DenseView::F64(a), DenseView::Values(b)) => {
            if b.iter().any(|v| v.is_empty()) {
                return None;
            }
            let mut out = Vec::with_capacity(len);
            out.extend(a.iter().map(|&f| Value::from_f64(f)));
            out.extend_from_slice(b);
            Some(ElementsKind::PackedValues(out))
        }
        (DenseView::Values(a), DenseView::F64(b)) => {
            if a.iter().any(|v| v.is_empty()) {
                return None;
            }
            let mut out = Vec::with_capacity(len);
            out.extend_from_slice(a);
            out.extend(b.iter().map(|&f| Value::from_f64(f)));
            Some(ElementsKind::PackedValues(out))
        }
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

#[inline(always)]
pub(super) fn alloc_empty_array(vm: &mut Vm, proto: ObjectId) -> Value {
    #[cfg(not(feature = "gc_zeal"))]
    {
        vm.heap.alloc_dense_array_cell_raw(0, Some(proto))
    }
    #[cfg(feature = "gc_zeal")]
    {
        let _ = proto;
        new_array(vm, ElementsKind::Empty)
    }
}

#[inline(always)]
pub(super) fn alloc_inline_values(vm: &mut Vm, proto: ObjectId, slice: &[Value]) -> Value {
    #[cfg(not(feature = "gc_zeal"))]
    {
        match slice {
            [] => alloc_empty_array(vm, proto),
            [a] => vm.heap.alloc_inline_c1(1, *a, Value::EMPTY, Some(proto)),
            [a, b] => vm.heap.alloc_inline_c1(2, *a, *b, Some(proto)),
            [a, b, c] => vm
                .heap
                .alloc_inline_c2(3, *a, *b, *c, Value::EMPTY, Some(proto)),
            [a, b, c, d] => vm.heap.alloc_inline_c2(4, *a, *b, *c, *d, Some(proto)),
            _ => unreachable!(),
        }
    }
    #[cfg(feature = "gc_zeal")]
    {
        if slice.is_empty() {
            alloc_empty_array(vm, proto)
        } else {
            let _ = proto;
            crate::vm::iter_gen::alloc_inline_array_zeal(vm, slice)
        }
    }
}

#[inline(never)]
fn slice_inline_fast(
    vm: &mut Vm,
    id: ObjectId,
    len: u32,
    start_arg: Value,
    end_arg: Value,
    proto: ObjectId,
) -> Value {
    let mut buf = [Value::EMPTY; 4];
    let items = vm.heap.copy_inline_elements(id, len, &mut buf);
    let len = items.len() as u32;
    let Some(start) = plain_slice_bound(start_arg, len, 0) else {
        return Value::EMPTY;
    };
    let Some(end) = plain_slice_bound(end_arg, len, len) else {
        return Value::EMPTY;
    };
    let lo = start as usize;
    let hi = (end as usize).max(lo);
    let sub = &items[lo..hi];
    if sub.iter().any(|value| value.is_empty()) {
        return Value::EMPTY;
    }
    if vm.fuel != u64::MAX && vm.charge_work(sub.len() as u64).is_err() {
        return Value::EMPTY;
    }
    alloc_inline_values(vm, proto, sub)
}

#[inline(never)]
pub(crate) fn slice_fast(vm: &mut Vm, this: Value, start_arg: Value, end_arg: Value) -> Value {
    let Some(proto) = vm.intrinsics.array_proto else {
        return Value::EMPTY;
    };
    let source = match plain_array_source_with_proto(vm, this, proto) {
        Some(source) => source,
        None => match slice_source_elements_other(vm, this) {
            Some(Some(elements)) => PlainSource::Arena(elements),
            Some(None) => PlainSource::Empty,
            None => return Value::EMPTY,
        },
    };
    if !array_species_is_default(vm) {
        return Value::EMPTY;
    }
    match source {
        PlainSource::Inline(id, len) => slice_inline_fast(vm, id, len, start_arg, end_arg, proto),
        PlainSource::Arena(elements) => {
            #[cfg(not(feature = "gc_zeal"))]
            if let Some(out) = slice_i32_fast(vm, elements, start_arg, end_arg, proto) {
                return out;
            }
            slice_fast_other(vm, this, Some(elements), start_arg, end_arg, proto)
        }
        PlainSource::Empty => slice_fast_other(vm, this, None, start_arg, end_arg, proto),
    }
}

#[inline(never)]
fn slice_fast_other(
    vm: &mut Vm,
    this: Value,
    elements: Option<ElementsId>,
    start_arg: Value,
    end_arg: Value,
    proto: ObjectId,
) -> Value {
    let mut small = [Value::EMPTY; 4];
    let small_count = {
        let kind = match elements {
            Some(id) => match vm.heap.elements.get(id) {
                Some(kind) => kind,
                None => return Value::EMPTY,
            },
            None => &EMPTY_ELEMENTS,
        };
        let Some(dense) = kind.as_dense() else {
            return Value::EMPTY;
        };
        let len = dense.len() as u32;
        let Some(start) = plain_slice_bound(start_arg, len, 0) else {
            return Value::EMPTY;
        };
        let Some(end) = plain_slice_bound(end_arg, len, len) else {
            return Value::EMPTY;
        };
        let lo = start as usize;
        let hi = (end as usize).max(lo);
        let count = hi - lo;
        if count <= 4 {
            match dense {
                DenseView::Empty => {}
                DenseView::I32(data) => {
                    for (slot, &n) in small.iter_mut().zip(&data[lo..hi]) {
                        *slot = Value::from_i32(n);
                    }
                }
                DenseView::F64(data) => {
                    for (slot, &f) in small.iter_mut().zip(&data[lo..hi]) {
                        *slot = Value::from_f64(f);
                    }
                }
                DenseView::Values(data) => {
                    for (slot, &v) in small.iter_mut().zip(&data[lo..hi]) {
                        if v.is_empty() {
                            return Value::EMPTY;
                        }
                        *slot = v;
                    }
                }
            }
            Some(count)
        } else {
            None
        }
    };
    if let Some(count) = small_count {
        if vm.fuel != u64::MAX && vm.charge_work(count as u64).is_err() {
            return Value::EMPTY;
        }
        return alloc_inline_values(vm, proto, &small[..count]);
    }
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
    if matches!(sliced.as_dense(), Some(DenseView::Values(_))) {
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
#[inline(always)]
fn slice_i32_fast(
    vm: &mut Vm,
    id: ElementsId,
    start_arg: Value,
    end_arg: Value,
    proto: crate::value::ObjectId,
) -> Option<Value> {
    let (lo, hi, d0, d1, d2, d3) = {
        let Some(DenseView::I32(slice)) = vm.heap.elements.get(id)?.as_dense() else {
            return None;
        };
        let len = slice.len() as u32;
        let Some(start) = plain_slice_bound(start_arg, len, 0) else {
            return Some(Value::EMPTY);
        };
        let Some(end) = plain_slice_bound(end_arg, len, len) else {
            return Some(Value::EMPTY);
        };
        let lo = start as usize;
        let hi = (end as usize).max(lo);
        let sub = slice.get(lo..hi).unwrap_or(&[]);
        let (d0, d1, d2, d3) = match *sub {
            [a, b, c, d] => (a, b, c, d),
            [a, b, c] => (a, b, c, 0),
            [a, b] => (a, b, 0, 0),
            [a] => (a, 0, 0, 0),
            _ => (0, 0, 0, 0),
        };
        (lo, hi, d0, d1, d2, d3)
    };
    let count = hi - lo;
    if !charge_work_ok(vm, count as u64) {
        return Some(Value::EMPTY);
    }
    if count == 0 {
        return Some(vm.heap.alloc_dense_array_cell_raw(0, Some(proto)));
    }
    if count <= 2 {
        let v1 = if count == 2 {
            Value::from_i32(d1)
        } else {
            Value::EMPTY
        };
        return Some(
            vm.heap
                .alloc_inline_c1(count as u32, Value::from_i32(d0), v1, Some(proto)),
        );
    }
    if count <= 4 {
        let v3 = if count == 4 {
            Value::from_i32(d3)
        } else {
            Value::EMPTY
        };
        return Some(vm.heap.alloc_inline_c2(
            count as u32,
            Value::from_i32(d0),
            Value::from_i32(d1),
            Value::from_i32(d2),
            v3,
            Some(proto),
        ));
    }
    let elem_raw = vm.heap.alloc_sliced_i32_slot(id, lo, hi);
    Some(vm.heap.alloc_dense_array_cell_raw(elem_raw, Some(proto)))
}

#[inline(never)]
fn concat_inline_fast(
    vm: &mut Vm,
    this: Value,
    other: Value,
    ls: PlainSource,
    rs: PlainSource,
    proto: ObjectId,
) -> Value {
    let mut lbuf = [Value::EMPTY; 4];
    let mut rbuf = [Value::EMPTY; 4];
    let llen = match ls {
        PlainSource::Inline(id, len) => vm.heap.copy_inline_elements(id, len, &mut lbuf).len(),
        _ => 0,
    };
    let rlen = match rs {
        PlainSource::Inline(id, len) => vm.heap.copy_inline_elements(id, len, &mut rbuf).len(),
        _ => 0,
    };
    let mut small = [Value::EMPTY; 4];
    let (kind_or_small, total) = {
        let left = match ls {
            PlainSource::Empty => SideData::Empty,
            PlainSource::Inline(..) => SideData::Inline(&lbuf[..llen]),
            PlainSource::Arena(id) => match vm.heap.elements.get(id) {
                Some(kind) => SideData::Arena(kind),
                None => return Value::EMPTY,
            },
        };
        let right = match rs {
            PlainSource::Empty => SideData::Empty,
            PlainSource::Inline(..) => SideData::Inline(&rbuf[..rlen]),
            PlainSource::Arena(id) => match vm.heap.elements.get(id) {
                Some(kind) => SideData::Arena(kind),
                None => return Value::EMPTY,
            },
        };
        let Some((left_len, left_i32, left_num)) = side_info(left) else {
            return Value::EMPTY;
        };
        let Some((right_len, right_i32, right_num)) = side_info(right) else {
            return Value::EMPTY;
        };
        let total = left_len + right_len;
        if total > MAX_DENSE_ARRAY_LEN as usize {
            return Value::EMPTY;
        }
        if total <= 4 {
            let n = copy_side_values(left, &mut small);
            copy_side_values(right, &mut small[n..]);
            (None, total)
        } else {
            let kind = if left_i32 && right_i32 {
                let mut out = Vec::with_capacity(total);
                extend_i32(left, &mut out);
                extend_i32(right, &mut out);
                ElementsKind::PackedI32(out)
            } else if left_num && right_num {
                let mut out = Vec::with_capacity(total);
                extend_f64(left, &mut out);
                extend_f64(right, &mut out);
                ElementsKind::PackedF64(out)
            } else {
                let mut out = Vec::with_capacity(total);
                extend_values(left, &mut out);
                extend_values(right, &mut out);
                ElementsKind::PackedValues(out)
            };
            (Some(kind), total)
        }
    };
    if vm.fuel != u64::MAX && vm.charge_work(total as u64).is_err() {
        return Value::EMPTY;
    }
    let Some(kind) = kind_or_small else {
        return alloc_inline_values(vm, proto, &small[..total]);
    };
    if matches!(kind.as_dense(), Some(DenseView::Values(_))) {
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

#[inline(never)]
pub(crate) fn concat_fast(vm: &mut Vm, this: Value, other: Value) -> Value {
    if !this.is_object() || !array_concat_is_default(vm) {
        return Value::EMPTY;
    }
    let Some(proto) = vm.intrinsics.array_proto else {
        return Value::EMPTY;
    };
    let Some(ls) = plain_array_source_with_proto(vm, this, proto) else {
        return Value::EMPTY;
    };
    let rs = if other.to_bits() == this.to_bits() {
        ls
    } else {
        let Some(rs) = plain_array_source_with_proto(vm, other, proto) else {
            return Value::EMPTY;
        };
        rs
    };
    if matches!(ls, PlainSource::Inline(..)) || matches!(rs, PlainSource::Inline(..)) {
        return concat_inline_fast(vm, this, other, ls, rs, proto);
    }
    let le = match ls {
        PlainSource::Arena(id) => Some(id),
        _ => None,
    };
    let re = match rs {
        PlainSource::Arena(id) => Some(id),
        _ => None,
    };
    #[cfg(not(feature = "gc_zeal"))]
    if let (Some(le_id), Some(re_id)) = (le, re)
        && let Some(out) = vm.concat_i32_arrays_vm(le_id, re_id, Some(proto))
    {
        return out;
    }
    concat_fast_other(vm, this, other, le, re, proto)
}

#[inline(never)]
fn concat_fast_other(
    vm: &mut Vm,
    this: Value,
    other: Value,
    le: Option<ElementsId>,
    re: Option<ElementsId>,
    proto: ObjectId,
) -> Value {
    let mut small = [Value::EMPTY; 4];
    let (kind_or_small, len) = {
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
        if len <= 4 {
            let (Some(ld), Some(rd)) = (lk.as_dense(), rk.as_dense()) else {
                return Value::EMPTY;
            };
            let Some(n) = copy_dense_values(ld, &mut small) else {
                return Value::EMPTY;
            };
            if copy_dense_values(rd, &mut small[n..]).is_none() {
                return Value::EMPTY;
            }
            (None, len)
        } else {
            let Some(kind) = join_two_kinds(lk, rk, len as usize) else {
                return Value::EMPTY;
            };
            (Some(kind), len)
        }
    };
    if vm.fuel != u64::MAX && vm.charge_work(len).is_err() {
        return Value::EMPTY;
    }
    let Some(kind) = kind_or_small else {
        return alloc_inline_values(vm, proto, &small[..len as usize]);
    };
    if matches!(kind.as_dense(), Some(DenseView::Values(_))) {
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

/// Only accepts `i32`/`undefined` bounds and hole-free dense arrays, so user conversions or
/// prototype index lookups cannot run on this path.
pub(super) fn slice_plain(vm: &mut Vm, this: Value, args: &[Value]) -> Option<R<Value>> {
    let start_arg = args.first().copied().unwrap_or(Value::UNDEFINED);
    let end_arg = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let had_fuel = vm.fuel > 0;
    let out = slice_fast(vm, this, start_arg, end_arg);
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
    let out = concat_fast(vm, this, other);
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
    use alloc::format;
    use alloc::string::String;

    use crate::counters::{Event, total};
    use crate::heap::FLAG_INLINE_ELEMENTS;
    use crate::value::Value;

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
        let assert_inline_i32 = |engine: &mut crate::Engine, expr: &str, expected: &[i32]| {
            let id = engine
                .eval_value(expr)
                .expect(expr)
                .as_object()
                .expect("obj");
            let heap = &engine.realm().vm.heap;
            let header = heap.header(id);
            assert_eq!(header.elements, None, "{expr}");
            assert_ne!(header.flags & FLAG_INLINE_ELEMENTS, 0, "{expr}");
            assert_eq!(header.aux_u32 as usize, expected.len(), "{expr}");
            for (i, &n) in expected.iter().enumerate() {
                assert_eq!(heap.inline_value(id, i as u8), Value::from_i32(n), "{expr}");
            }
        };
        assert_inline_i32(&mut engine, "a.slice(1)", &[2, 3, 4]);
        assert_inline_i32(&mut engine, "a.slice(2, 3)", &[3]);
        assert_inline_i32(&mut engine, "[1, 2].concat([3])", &[1, 2, 3]);
        for (expr, expected) in [("s.slice(1, 2)", "b"), ("['a'].concat([])", "a")] {
            let id = engine
                .eval_value(expr)
                .expect(expr)
                .as_object()
                .expect("obj");
            let heap = &engine.realm().vm.heap;
            let header = heap.header(id);
            assert_eq!(header.elements, None, "{expr}");
            assert_ne!(header.flags & FLAG_INLINE_ELEMENTS, 0, "{expr}");
            assert_eq!(header.aux_u32, 1, "{expr}");
            let sid = heap.inline_value(id, 0).as_string().expect("inline string");
            assert_eq!(heap.strings.to_rust_string_lossy(sid), expected, "{expr}");
        }
        let ce = engine
            .eval_value("e.concat([])")
            .expect("ce")
            .as_object()
            .expect("obj");
        let ce_header = engine.realm().vm.heap.header(ce);
        assert_eq!(ce_header.elements, None);
        assert_eq!(ce_header.flags & FLAG_INLINE_ELEMENTS, 0);
        if !cfg!(feature = "gc_zeal") {
            let before = total(Event::BuiltinCall);
            let sum = engine
                .eval_script(
                    "(function() { let n = 0; const ints = [1, 2, 3, 4, 5], strs = ['x', 'y']; \
                     for (let i = 0; i < 20; i++) { \
                     n += a.slice(1).length + a.concat(b).length + s.slice(1, 2).length \
                          + [1, 2].concat([3]).length + ['a'].concat([]).length \
                          + ints.concat(strs).length; \
                     } return n; })()",
                )
                .expect("loop");
            assert_eq!(sum, "420");
            assert_eq!(total(Event::BuiltinCall) - before, 0);
        }
    }

    #[test]
    fn mixed_kind_concat_shortcut_and_tiny_slice_inline() {
        let source = r#"(function() {
            const i5 = [1, 2, 3, 4, 5];
            const s5 = ['a', 'b', 'c', 'd', 'e'];
            const f5 = [1.5, 2.5, 3.5, 4.5, 5.5];
            const r1 = i5.concat(['a', 'b']).join();
            const r2 = s5.concat([1, 2]).join();
            const r3 = i5.concat([1.5, 2.5]).join();
            const r4 = f5.concat([1, 2]).join();
            const r5 = f5.concat(['x']).join();
            const r6 = s5.concat([1.5]).join();
            Array.prototype[0] = 'P0';
            const r7 = i5.concat([, 'a']).join();
            delete Array.prototype[0];
            return [r1, r2, r3, r4, r5, r6, r7].join('|');
        })()"#;
        assert_eq!(
            eval(source),
            "1,2,3,4,5,a,b|a,b,c,d,e,1,2|1,2,3,4,5,1.5,2.5|\
             1.5,2.5,3.5,4.5,5.5,1,2|1.5,2.5,3.5,4.5,5.5,x|a,b,c,d,e,1.5|1,2,3,4,5,P0,a"
        );
        if !cfg!(feature = "gc_zeal") {
            let mut engine = crate::Engine::new().expect("engine");
            engine
                .eval_script(
                    "var i5 = [1, 2, 3, 4, 5], s5 = ['a', 'b', 'c', 'd', 'e'], \
                     f5 = [1.5, 2.5, 3.5, 4.5, 5.5];",
                )
                .expect("setup");
            let before = total(Event::BuiltinCall);
            let sum = engine
                .eval_script(
                    "(function() { let n = 0; for (let i = 0; i < 20; i++) { \
                     n += i5.concat(s5).length + s5.concat(i5).length \
                          + i5.concat(f5).length + f5.concat(s5).length; \
                     } return n; })()",
                )
                .expect("mixed loop");
            assert_eq!(sum, "800");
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
