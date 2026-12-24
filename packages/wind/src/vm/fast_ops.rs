// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Checks that let the interpreter loop finish common operations without a slow call.

use crate::heap::{
    CELL_ARRAY_TAG_BASE, CELL_ELEM_SHIFT, ElementsKind, FLAG_CELL_ELEM_MASK, FLAG_CLEAN,
    FLAG_EXTENSIBLE, FLAG_IS_PROTO, FLAG_SHARED_ELEMENTS, ObjHeader, ObjectKind,
    canonical_f64_bits,
};
use crate::value::{ElementsId, ObjectId, ShapeId, Value};

use super::dispatch_cold::{cell_base, cells, typed_get_fast, typed_set_fast};
use super::{Vm, ops};

#[inline(always)]
pub(super) fn fast_get_elem_index(vm: &Vm, obj: Value, index: u32) -> Option<Value> {
    let cells = cells(vm);
    let id = obj.as_object()?;
    let base = cell_base(id);
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; header words lie inside the object's cell.
    let (word2, word3) = unsafe {
        (
            *cells.add((base + 2) as usize),
            *cells.add((base + 3) as usize),
        )
    };
    let cell_kind = (((word3 as u32) >> CELL_ELEM_SHIFT) & 0x7FF).wrapping_sub(CELL_ARRAY_TAG_BASE);
    if cell_kind < 3 {
        let start = word2 as u32;
        let len = (word2 >> 32) as u32;
        if index >= len {
            return None;
        }
        let words = vm.heap.cells.as_flattened();
        let value = if cell_kind == 0 {
            let bits = *words.get((start + (index >> 1)) as usize)?;
            Value::from_i32((bits >> ((index & 1) << 5)) as i32)
        } else {
            Value(*words.get((start + index) as usize)?)
        };
        return if value.is_empty() { None } else { Some(value) };
    }
    if ((word3 >> 16) & 0xFF) == ObjectKind::TypedArray as u64 {
        return typed_get_fast(vm, word2, (word3 >> 32) as u32, index);
    }
    get_arena_elem_cold(vm, id, word3, index)
}

#[inline(never)]
fn get_arena_elem_cold(vm: &Vm, id: ObjectId, word3: u64, index: u32) -> Option<Value> {
    if ((word3 >> 16) & 0xFF) == ObjectKind::Host as u64 {
        return None;
    }
    let elements = vm.heap.elements_of(id)?;
    let kind = vm.heap.elements.get(elements)?;
    let value = if let ElementsKind::PackedF64(data) = kind {
        Value::from_f64(*data.get(index as usize)?)
    } else if let ElementsKind::PackedI32(data) = kind {
        Value::from_i32(*data.get(index as usize)?)
    } else if let ElementsKind::PackedValues(data) = kind {
        *data.get(index as usize)?
    } else {
        return kind.get_unusual(index);
    };
    if value.is_empty() { None } else { Some(value) }
}

#[inline(always)]
fn set_cell_values_inline(
    vm: &mut Vm,
    id: ObjectId,
    word0: u64,
    word3: u64,
    start: usize,
    index: u32,
    value: Value,
) -> Option<bool> {
    let words = vm.heap.cells.as_flattened_mut();
    let slot = words.get_mut(start + index as usize)?;
    if *slot != Value::EMPTY.0 || word0 == vm.heap.shapes.plain_array_word0() {
        *slot = value.0;
        if value.is_gc_managed() && word3 & u64::from(FLAG_CLEAN) != 0 {
            vm.heap.record_write(id);
        }
        return Some(true);
    }
    append_array_element(vm, id, index, value)
}

#[inline(always)]
pub(super) fn fast_set_elem_index(
    vm: &mut Vm,
    target: Value,
    index: u32,
    value: Value,
) -> Option<bool> {
    let cells = cells(vm);
    let id = target.as_object()?;
    let base = cell_base(id);
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; header words lie inside the object's cell.
    let (word0, word2, word3) = unsafe {
        (
            *cells.add(base as usize),
            *cells.add((base + 2) as usize),
            *cells.add((base + 3) as usize),
        )
    };
    let cell_kind = (((word3 as u32) >> CELL_ELEM_SHIFT) & 0x7FF).wrapping_sub(CELL_ARRAY_TAG_BASE);
    if cell_kind < 3 {
        let checked = u64::from(FLAG_EXTENSIBLE | FLAG_IS_PROTO | FLAG_SHARED_ELEMENTS);
        let dense = (word0 as u32) == ShapeId::DENSE_ARRAY.0
            && word3 & checked == u64::from(FLAG_EXTENSIBLE)
            && index < (word2 >> 32) as u32;
        if dense {
            let start = word2 as u32 as usize;
            let at = index as usize;
            if cell_kind == 1 {
                if let Some(bits) = canonical_f64_bits(value) {
                    let words = vm.heap.cells.as_flattened_mut();
                    *words.get_mut(start + at)? = bits;
                    return Some(true);
                }
            } else if cell_kind == 0 {
                if let Some(int) = value.as_i32() {
                    let words = vm.heap.cells.as_flattened_mut();
                    let slot = words.get_mut(start + (at >> 1))?;
                    let shift = (at & 1) << 5;
                    *slot = (*slot & !(0xFFFF_FFFFu64 << shift)) | (u64::from(int as u32) << shift);
                    return Some(true);
                }
            } else {
                return set_cell_values_inline(vm, id, word0, word3, start, index, value);
            }
        }
        return append_array_element(vm, id, index, value);
    }
    if ((word3 >> 16) & 0xFF) == ObjectKind::TypedArray as u64 {
        return typed_set_fast(vm, word2, (word3 >> 32) as u32, index, value);
    }
    set_non_cell_elem_cold(vm, id, word3, index, value)
}

#[inline(never)]
fn set_non_cell_elem_cold(
    vm: &mut Vm,
    id: ObjectId,
    word3: u64,
    index: u32,
    value: Value,
) -> Option<bool> {
    let kind = (word3 >> 16) & 0xFF;
    if kind == ObjectKind::Array as u64 {
        let (_, word1, _) = vm.heap.array_header_words(id)?;
        let elements_raw = word1 as u32;
        return overwrite_array_element(vm, id, word3, elements_raw, index, value)
            .or_else(|| append_array_element(vm, id, index, value));
    }
    if kind == ObjectKind::Host as u64
        || word3 & u64::from(FLAG_EXTENSIBLE) == 0
        || vm.heap.header(id).shape != ShapeId::EMPTY
    {
        return None;
    }
    let elements = vm.heap.elements_of(id)?;
    set_lone_element(vm, id, elements, index, value)
}

impl Vm {
    /// Reports whether a hole of array `id` may be filled without looking at its prototypes.
    /// Kept `#[inline(always)]` with direct arguments so `run_u32` never materializes a closure.
    #[inline(always)]
    pub(crate) fn plain_array_hole_clear(
        cells: &[[u64; 2]],
        shapes: &crate::shape::ShapeTable,
        id: ObjectId,
    ) -> bool {
        cells
            .get(id.raw() as usize)
            .is_some_and(|cell| cell[0] == shapes.plain_array_word0())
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
    let expected = vm.heap.shapes.plain_array_word0();
    let (word0, word1, word3) = vm.heap.array_header_words(id)?;
    if !is_plain_array_word3(word3) {
        return None;
    }
    if word3 & u64::from(FLAG_CELL_ELEM_MASK) != 0 {
        if word0 != expected && !append_proto_clear(vm, word0, index) {
            return None;
        }
        if let Some(result) = vm.heap.cell_fill_or_append(id, index, value) {
            return Some(result);
        }
        let header = vm.heap.header(id);
        let elements = header.elements?;
        return vm.heap.elements.fill_or_append(elements, index, value);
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
    if let Some(elements) = ElementsId::from_raw(word1 as u32) {
        if word0 != expected {
            return push_array_element_slow(vm, word0, elements, value);
        }
        return vm.heap.elements.push_one(elements, value);
    }
    if word3 & u64::from(FLAG_CELL_ELEM_MASK) != 0 {
        if word0 != expected && !push_cell_proto_clear(vm, word0, id) {
            return Value::EMPTY;
        }
        return vm.heap.cell_push_one(id, value);
    }
    push_first_element(vm, id, word0, expected, value)
}

#[cold]
#[inline(never)]
fn push_cell_proto_clear(vm: &mut Vm, word0: u64, id: ObjectId) -> bool {
    if ShapeId(word0 as u32) != ShapeId::DENSE_ARRAY {
        return false;
    }
    let proto = ObjectId::from_raw((word0 >> 32) as u32);
    let length = vm.heap.elements_len(id);
    super::ic::inherits_no_index_at(vm, proto, length)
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
    if header.cell_elem_tag() != 0 {
        return vm.heap.cell_pop(id);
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
#[path = "fast_ops_tests.rs"]
mod tests;
