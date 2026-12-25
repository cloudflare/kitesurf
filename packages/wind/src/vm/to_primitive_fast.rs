// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fast primitive conversion for clean ordinary objects, dense arrays, and empty-string `+`.
//! Bypasses property walks and nested JS calls when prototypes and shapes stay unmodified.

use crate::heap::{FLAG_ERROR, FLAG_TRACE, ObjectKind};
use crate::value::{ShapeId, StringId, Value};
use crate::vm::Vm;

pub(super) const EMPTY_STRING_BITS: u64 = Value::from_string(StringId::EMPTY).to_bits();
const TAG_OBJECT_INDEX: usize = 2;

#[inline(always)]
fn cached_object_tag(vm: &mut Vm) -> Value {
    if let Some(value) = vm.to_string_tags[TAG_OBJECT_INDEX] {
        return value;
    }
    fill_object_tag(vm)
}

#[cold]
#[inline(never)]
fn fill_object_tag(vm: &mut Vm) -> Value {
    let id = vm.heap.strings.literal_ascii(b"[object Object]");
    let value = Value::from_string(id);
    vm.to_string_tags[TAG_OBJECT_INDEX] = Some(value);
    value
}

#[inline(always)]
fn cached_undefined_text(vm: &mut Vm) -> Value {
    if let Some(value) = vm.type_names[0] {
        return value;
    }
    fill_undefined_text(vm)
}

#[cold]
#[inline(never)]
fn fill_undefined_text(vm: &mut Vm) -> Value {
    let id = vm.heap.strings.literal_ascii(b"undefined");
    let value = Value::from_string(id);
    vm.type_names[0] = Some(value);
    value
}

/// Converts a clean plain object or dense array to its primitive string without calls or roots.
/// Returns `None` for any mutated prototype, custom hook, exotic object, or non-dense array.
#[inline(never)]
pub(crate) fn to_primitive_object_fast(vm: &mut Vm, value: Value) -> Option<Value> {
    let id = value.as_object()?;
    let header = vm.heap.header(id);
    match header.kind {
        ObjectKind::Ordinary => {
            if header.proto != vm.intrinsics.object_proto
                || header.flags & (FLAG_ERROR | FLAG_TRACE) != 0
                || vm.global_object == Some(id)
            {
                return None;
            }
            let shape = header.shape;
            let clean_shape = shape == ShapeId::EMPTY
                || (shape.is_dynamic() && !vm.heap.shapes.has_custom_to_primitive(shape));
            if !clean_shape || !crate::vm::name_lists::clean_to_primitive_protos(vm) {
                return None;
            }
            Some(cached_object_tag(vm))
        }
        ObjectKind::Array => {
            if header.shape != ShapeId::DENSE_ARRAY
                || header.proto != vm.intrinsics.array_proto
                || !crate::vm::name_lists::clean_to_primitive_protos(vm)
            {
                return None;
            }
            let joined = crate::builtins::array::join::join_plain(vm, value, Value::UNDEFINED);
            (!joined.is_empty()).then_some(joined)
        }
        _ => None,
    }
}

/// Evaluates `'' + other` or `other + ''` directly without `TextBuilder` or rooting overhead.
/// Leaves symbols, BigInts, and non-clean objects to the general `+` slow path.
#[inline(never)]
pub(super) fn add_with_empty(vm: &mut Vm, other: Value) -> Option<Value> {
    if other.is_string() {
        return Some(other);
    }
    if other.is_object() {
        return to_primitive_object_fast(vm, other);
    }
    if other.is_undefined() {
        return Some(cached_undefined_text(vm));
    }
    vm.heap
        .strings
        .primitive_text(other)
        .map(Value::from_string)
}

#[cfg(test)]
#[path = "to_primitive_fast_tests.rs"]
mod tests;
