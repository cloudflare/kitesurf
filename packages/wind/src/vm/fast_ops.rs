// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Checks that let the interpreter loop finish common operations without a slow call.

use crate::heap::{
    ElementsKind, FLAG_EXTENSIBLE, FLAG_FROZEN, FLAG_IS_PROTO, FLAG_SHARED_ELEMENTS, ObjHeader,
    ObjectKind,
};
use crate::value::{ElementsId, ObjectId, ShapeId, Value};

use super::{Vm, ops};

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
    let checked = u64::from(
        FLAG_EXTENSIBLE | FLAG_IS_PROTO | FLAG_SHARED_ELEMENTS | crate::heap::FLAG_INLINE_ELEMENTS,
    );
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
    let inline_want = u64::from(FLAG_EXTENSIBLE | crate::heap::FLAG_INLINE_ELEMENTS)
        | (u64::from(ObjectKind::Array as u8) << 16);
    let inline_checked = u64::from(
        FLAG_EXTENSIBLE
            | FLAG_FROZEN
            | FLAG_IS_PROTO
            | FLAG_SHARED_ELEMENTS
            | crate::heap::FLAG_INLINE_ELEMENTS,
    ) | (0xFF << 16);
    if word3 & inline_checked == inline_want && ShapeId(word0 as u32) == ShapeId::DENSE_ARRAY {
        let len = (word3 >> 32) as u32;
        if index > len {
            return None;
        }
        if word0 != expected && !append_proto_clear(vm, word0, index) {
            return None;
        }
        let elements = vm.heap.own_elements(id)?;
        return vm.heap.fill_or_append_element(elements, index, value);
    }
    if !is_plain_array_word3(word3) {
        return shared_array_write(vm, id, word0, word1, word3, index, value);
    }
    let Some(elements) = ElementsId::from_raw(word1 as u32) else {
        return append_first_element(vm, id, word0, expected, index, value);
    };
    if word0 != expected && !append_proto_clear(vm, word0, index) {
        return None;
    }
    vm.heap.fill_or_append_element(elements, index, value)
}

/// Keeps shared-element array overwrites off the full `set_elem_slow` path so no-op writes stay
/// shared and fast while non-shared arrays never enter this branch.
#[inline]
fn shared_array_write(
    vm: &mut Vm,
    id: ObjectId,
    word0: u64,
    word1: u64,
    word3: u64,
    index: u32,
    value: Value,
) -> Option<bool> {
    let flags = FLAG_EXTENSIBLE | FLAG_FROZEN | FLAG_IS_PROTO | FLAG_SHARED_ELEMENTS;
    let checked = u64::from(flags) | (0xFF << 16);
    let want = u64::from(FLAG_EXTENSIBLE | FLAG_SHARED_ELEMENTS)
        | (u64::from(ObjectKind::Array as u8) << 16);
    if word3 & checked != want || ShapeId(word0 as u32) != ShapeId::DENSE_ARRAY {
        return None;
    }
    let elements = ElementsId::from_raw(word1 as u32)?;
    vm.heap.overwrite_shared_element(id, elements, index, value)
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
    vm.heap.push_element(elements, value)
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
    vm.heap.push_element(elements, value)
}

/// Appends two or more arguments to a plain dense array without entering `array_push`.
/// Checks prototype cleanliness and dense capacity upfront so any fallback leaves state intact.
#[inline(never)]
pub(super) fn push_array_many(vm: &mut Vm, id: ObjectId, window: usize, count: usize) -> Value {
    if count < 2
        || window
            .checked_add(2 + count)
            .is_none_or(|end| end > vm.regs.len())
    {
        return Value::EMPTY;
    }
    let expected = vm.heap.shapes.plain_array_word0();
    let Some((word0, word1, word3)) = vm.heap.array_header_words(id) else {
        return Value::EMPTY;
    };
    let checked = u64::from(
        FLAG_EXTENSIBLE | FLAG_IS_PROTO | FLAG_SHARED_ELEMENTS | crate::heap::FLAG_INLINE_ELEMENTS,
    ) | (0xFF << 16);
    let inline_want = u64::from(FLAG_EXTENSIBLE | crate::heap::FLAG_INLINE_ELEMENTS)
        | (u64::from(ObjectKind::Array as u8) << 16);
    let inline = word0 == expected && word3 & checked == inline_want;
    if word0 != expected || (!is_plain_array_word3(word3) && !inline) {
        return Value::EMPTY;
    }
    let max = super::MAX_DENSE_ARRAY_LEN as usize;
    let (elements, start) = if inline {
        if ((word3 >> 32) as usize) + count > max {
            return Value::EMPTY;
        }
        let Some(elements) = vm.heap.own_elements(id) else {
            return Value::EMPTY;
        };
        (elements, 0)
    } else {
        match ElementsId::from_raw(word1 as u32) {
            Some(elements) => {
                let Some(kind) = vm.heap.elements.get(elements) else {
                    return Value::EMPTY;
                };
                if matches!(kind, ElementsKind::Sparse(_)) || (kind.len() as usize) + count > max {
                    return Value::EMPTY;
                }
                (elements, 0)
            }
            None => {
                if count > max {
                    return Value::EMPTY;
                }
                let first = vm.regs[window + 2];
                vm.heap.attach_first_element(id, first);
                let Some(elements) = vm.heap.elements_of(id) else {
                    return Value::EMPTY;
                };
                (elements, 1)
            }
        }
    };
    let mut len = Value::EMPTY;
    for offset in start..count {
        let value = vm.regs[window + 2 + offset];
        len = vm.heap.push_element(elements, value);
    }
    len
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

/// Removes the last element as `pop` does, returning `Value::EMPTY` for holes or special arrays.
/// Returning a register `Value` avoids an `sret` shadow-stack frame in `call_known_slot`.
pub(super) fn pop_array_element(vm: &mut Vm, id: ObjectId) -> Value {
    let header = vm.heap.header(id);
    if !is_plain_array(header) {
        return Value::EMPTY;
    }
    let Some(elements) = header.elements else {
        return Value::UNDEFINED;
    };
    let Some(mut kind) = vm.heap.elements.get_mut_to_pop(elements) else {
        return Value::EMPTY;
    };
    match &mut *kind {
        ElementsKind::PackedI32(data) => data.pop().map_or(Value::EMPTY, Value::from_i32),
        ElementsKind::PackedF64(data) => data.pop().map_or(Value::EMPTY, Value::from_f64),
        ElementsKind::PackedValues(data) => match data.last() {
            Some(&value) if !value.is_empty() => {
                data.pop();
                value
            }
            _ => Value::EMPTY,
        },
        ElementsKind::InlineI32 { len, data } => {
            let Some(last) = usize::from(*len).checked_sub(1) else {
                return Value::EMPTY;
            };
            let Some(&value) = data.get(last) else {
                return Value::EMPTY;
            };
            if last == 0 {
                *kind = ElementsKind::Empty;
            } else {
                *len = last as u8;
            }
            Value::from_i32(value)
        }
        ElementsKind::InlineValue(value) => {
            let value = *value;
            *kind = ElementsKind::Empty;
            value
        }
        _ => Value::EMPTY,
    }
}

/// Whether header `word3` marks an extensible non-prototype dense array.
/// A list shared with other arrays has to be copied first, so such an array is not plain.
#[inline(always)]
fn is_plain_array_word3(word3: u64) -> bool {
    let flags =
        FLAG_EXTENSIBLE | FLAG_IS_PROTO | FLAG_SHARED_ELEMENTS | crate::heap::FLAG_INLINE_ELEMENTS;
    let checked = u64::from(flags) | (0xFF << 16);
    let want = u64::from(FLAG_EXTENSIBLE) | (u64::from(ObjectKind::Array as u8) << 16);
    word3 & checked == want
}

/// Whether elements can come and go without any other effect. Freezing and sealing also make
/// an array inextensible, and a protected `length` gives it another shape.
#[inline(always)]
fn is_plain_array(header: ObjHeader) -> bool {
    let checked =
        FLAG_EXTENSIBLE | FLAG_IS_PROTO | FLAG_SHARED_ELEMENTS | crate::heap::FLAG_INLINE_ELEMENTS;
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
        if let (Some(equal), _) = vm.heap.strings.same_text_with_work(a, b) {
            return Some(equal);
        }
        return (vm.fuel == u64::MAX).then(|| vm.heap.strings.same_text(a, b));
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
