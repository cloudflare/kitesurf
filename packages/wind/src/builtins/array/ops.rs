// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Join formatting, splice and sort, searching, ES2023 copies, and iterators.

use super::sort_host::{collect_sortable, sort_defined_values, sort_generic};
use super::*;
use crate::heap::{ElementsKind, ObjectKind, SlabClass};
use crate::string::{Text, TextBuilder, invalid_string_length};
use crate::vm::{get_property, ops, set_property};

pub(super) fn to_string_id_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> R<StringId> {
    if let Some(id) = value.as_string() {
        return Ok(id);
    }
}

pub(super) fn join_to_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    separator: Value,
) -> R<Value> {
        let mut out = TextBuilder::from_pooled(vm.scratch.take_bytes());
        let (id, buf) = out.try_finish_pooled(&mut vm.heap.strings)?;
        vm.scratch.put_bytes(buf);
        Ok(Value::from_string(id))
}

fn join_into(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
) -> R<()> {
    let object_id = target.as_object();
    if let Some(id) = object_id
    {
        return Ok(());
    }
    }
}

fn write_join_parts(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    len: u64,
) -> R<()> {
            if out.is_failed() {
                return Err(invalid_string_length());
            }
        if index > 0 {
        }
        let value = get_at(vm, host, target, index)?;
        if out.is_failed() {
            return Err(invalid_string_length());
        }
    }
    Ok(())
}

pub(super) fn append_join_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> R<()> {
        return Ok(());
    }
    if let Some(object_id) = value.as_object() {
        }
    }
    Ok(())
}

pub(super) fn splice(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        root_args(vm, args);
        let len = length_of(vm, host, this)?;
        let (start, delete_count, items) = splice_plan(vm, host, args, len)?;
        let target = species_create(vm, host, this, delete_count)?;
        if target.is_none()
            && let (Ok(start32), Ok(delete32)) = (u32::try_from(start), u32::try_from(delete_count))
            && let moved = (len - start) + items.len() as u64
            && let Some(id) = charged_dense_range(vm, this, moved, start..len)?
        {
            let item_count = items.len() as u32;
            let new_len = len
                .saturating_sub(delete_count)
                .saturating_add(u64::from(item_count));
            let new_start = array_len(vm, id);
            let new_count = new_len.saturating_sub(u64::from(new_start));
            if let Ok(new_count32) = u32::try_from(new_count)
                && proto_range_clear(vm, id, new_start, new_count32)
                && let Some(elements) = vm.heap.elements_of(id)
            {
                let deleted = vm.heap.elements.get_mut(elements).and_then(|mut kind| {
                    array_ops::splice_dense(&mut kind, start32, delete32, items, len)
                });
                if let Some(deleted) = deleted {
                    return array_from_kind(vm, deleted);
                }
            }
        }
        let plan = SplicePlan {
            len,
            start,
            delete_count,
            items,
            species_target: target,
        };
        splice_generic(vm, host, this, &plan)
    })
}

fn splice_plan<'a>(
    vm: &mut Vm,
    host: Host<'_>,
    args: &'a [Value],
    len: u64,
) -> R<(u64, u64, &'a [Value])> {
    let start = normalize_index_u64(vm, host, arg(args, 0), len, 0)?;
    let delete_count = splice_delete_count(vm, host, args, len, start)?;
    let items: &[Value] = if args.len() > 2 { &args[2..] } else { &[] };
    Ok((start, delete_count, items))
}

fn spliced_length(len: u64, delete_count: u64, item_count: u64) -> R<u64> {
    let new_len = u128::from(len) - u128::from(delete_count) + u128::from(item_count);
    if new_len > u128::from(MAX_SAFE_LENGTH_U64) {
        return Err(err(ErrorKind::TypeError, "Invalid array length"));
    }
    Ok(new_len as u64)
}

struct SplicePlan<'a> {
    len: u64,
    start: u64,
    delete_count: u64,
    items: &'a [Value],
    species_target: Option<Value>,
}

fn splice_delete_count(vm: &mut Vm, host: Host<'_>, args: &[Value], len: u64, at: u64) -> R<u64> {
    let remaining = len - at;
    if args.is_empty() {
        return Ok(0);
    }
    if args.len() < 2 {
        return Ok(remaining);
    }
    let count_value = arg(args, 1);
    let number = if let Some(int) = count_value.as_i32() {
        f64::from(int)
    } else {
        to_num(vm, host, count_value)?
    };
    if number.is_nan() || number <= 0.0 {
        return Ok(0);
    }
    if number.is_infinite() {
        return Ok(remaining);
    }
    Ok(capped as u64)
}

fn splice_generic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target_value: Value,
    plan: &SplicePlan<'_>,
) -> R<Value> {
    let SplicePlan {
        len,
        start,
        delete_count,
        items,
        species_target,
    } = *plan;
    let deleted_end = start + delete_count;
    let mut removed = Vec::new();
    for index in start..deleted_end {
        if let Some(value) = present_at(vm, host, target_value, index)? {
            vm.root_temp(value);
            if let Some(result) = species_target {
                create_data_property_or_throw(vm, host, result, index - start, value)?;
            } else {
                removed.push(value);
            }
        } else if species_target.is_none() {
            removed.push(Value::EMPTY);
        }
    }
    if let Some(result) = species_target {
        write_length(vm, host, result, delete_count)?;
    }
    let item_count = items.len() as u64;
    let new_len = spliced_length(len, delete_count, item_count)?;
    if item_count < delete_count {
        let delta = delete_count - item_count;
        for index in deleted_end..len {
            copy_position(vm, host, target_value, index, index - delta)?;
        }
        let mut cursor = len;
        while cursor > new_len {
            cursor -= 1;
            delete_at(vm, host, target_value, cursor)?;
        }
    } else if item_count > delete_count {
        let delta = item_count - delete_count;
        let mut cursor = len;
        while cursor > deleted_end {
            cursor -= 1;
            copy_position(vm, host, target_value, cursor, cursor + delta)?;
        }
    }
    for (offset, &value) in items.iter().enumerate() {
        put_at(vm, host, target_value, start + offset as u64, value)?;
    }
    write_length(vm, host, target_value, new_len)?;
    match species_target {
        Some(result) => Ok(result),
        None => make_array_owned(vm, removed),
    }
}

pub(super) fn require_comparator(vm: &Vm, comparator: Value) -> R<()> {
    if comparator.is_undefined() || is_callable(vm, comparator) {
        return Ok(());
    }
    Err(err(
        ErrorKind::TypeError,
        &format!(
            "The comparison function must be either a function or undefined: {}",
            crate::builtins::describe::value_text(vm, comparator)
        ),
    ))
}

#[optimize(size)]
pub(super) fn sort_array_like(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    comparator: Value,
) -> R<()> {
    }
            }
        }
    }
}

#[optimize(size)]
pub(super) fn sort(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let comparator = arg(args, 0);
        vm.root_temp(comparator);
        require_comparator(vm, comparator)?;
        Ok(this)
    })
}

pub(super) fn slice_to_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    start: u64,
    end: u64,
    len: u64,
) -> R<Value> {
    if let (Ok(start32), Ok(end32)) = (u32::try_from(start), u32::try_from(end))
        && let Some(id) = target.as_object().filter(|&id| {
            let header = vm.heap.header(id);
            header.kind == ObjectKind::Array && header.shape != ShapeId::DICT
        })
        && let Some(sliced) = vm
            .heap
            .elements_of(id)
            .and_then(|elements| vm.heap.elements.get(elements))
            .and_then(|kind| {
                let has_holes = match kind {
                    ElementsKind::PackedValues(data) => data
                        .get(start32 as usize..(end32 as usize).min(data.len()))
                        .is_some_and(|slice| slice.iter().any(|value| value.is_empty())),
                    _ => false,
                };
                if has_holes || u64::from(kind.len()) != len {
                    return None;
                }
                array_ops::slice_dense(kind, start32, end32)
            })
    {
        return array_from_kind(vm, sliced);
    }
    with_roots(vm, |vm| {
        vm.root_temp(target);
        let mut values: Vec<Value> = Vec::new();
        for index in start..end {
            if let Some(value) = present_at(vm, host, target, index)? {
                vm.root_temp(value);
                values.push(value);
            } else {
                values.push(Value::EMPTY);
            }
        }
        make_array_owned(vm, values)
    })
}

fn same_value_zero(vm: &Vm, left: Value, right: Value) -> bool {
    if left.is_number() && right.is_number() {
        Value::same_value_zero(left, right)
    } else {
        ops::strict_eq_value(vm, left, right)
    }
}

fn from_index(vm: &mut Vm, host: Host<'_>, value: Value, len: u64) -> R<u64> {
    let relative = relative_index(vm, host, value, len)?;
    Ok(relative.clamp(0, len as i64) as u64)
}

pub(super) fn at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let len = length_of(vm, host, this)?;
        let index = relative_index(vm, host, arg(args, 0), len)?;
        if index < 0 || index >= len as i64 {
            return Ok(Value::UNDEFINED);
        }
        get_at(vm, host, this, index as u64)
    })
}

pub(super) fn index_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let len = length_of(vm, host, this)?;
        if len == 0 {
            return Ok(Value::from_i32(-1));
        }
        let search = arg(args, 0);
        let from = from_index(vm, host, arg(args, 1), len)?;
        }
        for index in from..len {
                return Ok(index_key(index));
            }
        }
        Ok(Value::from_i32(-1))
    })
}

pub(super) fn rindex(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let len = length_of(vm, host, this)?;
        if len == 0 {
            return Ok(Value::from_i32(-1));
        }
        let search = arg(args, 0);
        let len_i64 = len as i64;
        let start = if args.len() < 2 {
            len_i64 - 1
        } else {
            let relative = relative_index(vm, host, args[1], len)?;
            relative.min(len_i64 - 1)
        };
        if start < 0 {
            return Ok(Value::from_i32(-1));
        }
        let mut cursor = start;
        while cursor >= 0 {
            let index = cursor as u64;
            }
            cursor -= 1;
        }
        Ok(Value::from_i32(-1))
    })
}

pub(super) fn includes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let len = length_of(vm, host, this)?;
        if len == 0 {
            return Ok(FALSE);
        }
        let search = arg(args, 0);
        let from = from_index(vm, host, arg(args, 1), len)?;
        }
        for index in from..len {
            let value = get_at(vm, host, this, index)?;
            if same_value_zero(vm, value, search) {
                return Ok(TRUE);
            }
        }
        Ok(FALSE)
    })
}

#[optimize(size)]
pub(super) fn sorted(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    let comparator = arg(args, 0);
    require_comparator(vm, comparator)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(comparator);
        let len = length_of(vm, host, this)?;
        if len > u64::from(u32::MAX) {
            return Err(err(ErrorKind::RangeError, "Invalid array length"));
        }
        let (mut values, undefined_count) = collect_sortable(vm, host, this, len, false)?;
        sort_defined_values(vm, host, &mut values, comparator)?;
        values.resize(values.len() + undefined_count as usize, Value::UNDEFINED);
        make_array_owned(vm, values)
    })
}

#[rustfmt::skip]
// The inline slots of an iterator, in the order make_array_iterator defines them.
const FIELD_TARGET: u8 = 0;
const FIELD_INDEX: u8 = 1;
const FIELD_KIND: u8 = 2;

pub(super) fn make_array_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    kind: i32,
) -> R<Value> {
    if this.is_nullish() {
        return Err(err(
            ErrorKind::TypeError,
            "Cannot convert undefined or null to object",
        ));
    }
    with_roots(vm, |vm| {
        vm.root_temp(this);
        if let Some(shape) = vm.intrinsics.array_iterator_shape
            && let proto @ Some(_) = vm.intrinsics.array_iterator.proto
        {
            let class = SlabClass::Class2;
            let id = fresh_object(vm, ObjectKind::Ordinary, class, shape, proto);
            vm.heap.set_inline_value(id, FIELD_TARGET, this);
            vm.heap
                .set_inline_value(id, FIELD_INDEX, Value::from_i32(0));
            vm.heap
                .set_inline_value(id, FIELD_KIND, Value::from_i32(kind));
            return Ok(Value::from_object(id));
        }
        let Some(array_proto) = vm.intrinsics.array_proto else {
            return Err(err(ErrorKind::InternalError, "missing Array.prototype"));
        };
        let proto_value = get_property(
            vm,
            host,
            Value::from_object(array_proto),
            Atom::ARRAY_ITER_PROTO,
        )?;
        let id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            ShapeId::EMPTY,
            proto_value.as_object(),
        );
        let iterator = Value::from_object(id);
        vm.root_temp(iterator);
        // Other attributes would turn the iterator into a dictionary. No script sees the fields.
        let flags = PropertyFlags::DEFAULT;
        let index = Value::from_i32(0);
        let kind_value = Value::from_i32(kind);
        crate::builtins::object::define_data(vm, id, Atom::ARRAY_ITER_TARGET, this, flags)?;
        crate::builtins::object::define_data(vm, id, Atom::ARRAY_ITER_INDEX, index, flags)?;
        crate::builtins::object::define_data(vm, id, Atom::ARRAY_ITER_KIND, kind_value, flags)?;
        let shape = vm.heap.header(id).shape;
        vm.intrinsics.array_iterator_shape = (shape != ShapeId::DICT).then_some(shape);
        Ok(iterator)
    })
}

    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    make_array_iterator(vm, host, this, 0)
}

pub(super) fn values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    make_array_iterator(vm, host, this, 1)
}

    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    make_array_iterator(vm, host, this, 2)
}

pub(super) fn iter_next(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
/// Advances an unchanged iterator over the elements of a typed array, or over an array element
/// that is present. Every other case returns `None` before anything changed.
fn step_in_place(vm: &mut Vm, this: Value) -> R<Option<Value>> {
    let Some(id) = this.as_object() else {
        return Ok(None);
    };
    if Some(vm.heap.header(id).shape) != vm.intrinsics.array_iterator_shape {
        return Ok(None);
    }
    let target = vm.heap.inline_value(id, FIELD_TARGET);
    let index = vm.heap.inline_value(id, FIELD_INDEX).as_i32();
    let (Some(source), Some(index)) = (target.as_object(), index) else {
        return Ok(None);
    };
    if vm.heap.inline_value(id, FIELD_KIND).as_i32() != Some(1) || index == i32::MAX {
        return Ok(None);
    }
    let value = match vm.heap.kind_of(source) {
        ObjectKind::Array => vm
            .heap
            .elements_of(source)
            .and_then(|elements| vm.heap.elements.get_elem(elements, index as u32))
            .filter(|value| !value.is_empty()),
        ObjectKind::TypedArray => {
            let length = crate::builtins::typed_array::view::iteration_length(vm, target)?;
            if length.is_none_or(|length| index as u64 >= length) {
                return Ok(None);
            }
            crate::vm::property::typed_array_get(vm, source, index as u32)
        }
        _ => None,
    };
    if value.is_some() {
        let next = Value::from_i32(index + 1);
        vm.heap.set_inline_value(id, FIELD_INDEX, next);
    }
    Ok(value)
}

    if let Some(value) = step_in_place(vm, this)? {
        return Ok(Some(value));
    }
    with_roots(vm, |vm| {
        vm.root_temp(this);
        super::iter_slots::require_own_iterator_slots(vm, this)?;
        let kind_value = get_property(vm, host, this, kind_slot)?;
        let Some(kind) = kind_value.as_i32() else {
            return Err(err(
                ErrorKind::TypeError,
                "Array Iterator next called on incompatible receiver",
            ));
        };
        let target = get_property(vm, host, this, target_slot)?;
        if target.is_undefined() {
        }
        vm.root_temp(target);
        let len = match crate::builtins::typed_array::view::iteration_length(vm, target)? {
            Some(len) => len,
            None => length_of(vm, host, target)?,
        };
        let index_value = get_property(vm, host, this, index_slot)?;
        let index = to_length(vm, host, index_value)?;
        if index >= len {
            let _ = set_property(vm, host, this, target_slot, Value::UNDEFINED, false)?;
        }
        let value = match kind {
            0 => index_key(index),
            1 => get_at(vm, host, target, index)?,
            _ => {
                let element = get_at(vm, host, target, index)?;
                vm.root_temp(element);
                make_array(vm, &[index_key(index), element])?
            }
        };
        vm.root_temp(value);
        let next_index = Value::from_number((index + 1) as f64);
        let _ = set_property(vm, host, this, index_slot, next_index, false)?;
    })
}
