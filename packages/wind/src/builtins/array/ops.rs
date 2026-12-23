// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Join formatting, splice and sort, searching, ES2023 copies, and iterators.

use smallvec::SmallVec;

use super::array_ops::IndexEqMode;
use super::sort_host::{sort_defined_values, sort_generic};
use super::*;
use super::join::{self, COMMA};
use crate::builtins::{Host, err, fresh_object, make_array, to_str, to_text};
use crate::heap::{ElementsKind, ObjectKind, SlabClass};
use crate::string::{Text, TextBuilder};
use crate::value::{ObjectId, ShapeId, StringId, Value};
use crate::vm::{get_property, ops, set_property};

/// The arrays that one join is inside of, to notice cycles.
/// Kept off the heap, because hardly any join nests.
pub(super) type Active = SmallVec<[ObjectId; 4]>;

pub(super) fn to_string_id_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> R<StringId> {
    if let Some(id) = value.as_string() {
        return Ok(id);
    }
    if value.is_number() || value.is_bool() || value.is_nullish() || value.is_bigint() {
        return to_str(vm, host, value);
    }
    let text = to_rust_string(vm, host, value)?;
    Ok(vm.heap.strings.intern_str(&text))
}

pub(super) fn join_to_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    separator: Value,
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(target);
        let len = length_of(vm, host, target)?;
        let mut sep = TextBuilder::default();
        if separator.is_undefined() {
            sep.push_text(COMMA);
        } else {
            let id = to_string_id_value(vm, host, separator)?;
            sep.push_string(&vm.heap.strings, id);
        }
        let mut out = TextBuilder::default();
        let mut active: Active = target.as_object().into_iter().collect();
        write_join_parts(vm, host, target, len, sep.as_text(), &mut out, &mut active)?;
        Ok(Value::from_string(out.finish(&mut vm.heap.strings)))
    })
}

fn join_into(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    out: &mut TextBuilder,
    active: &mut Active,
) -> R<()> {
    let object_id = target.as_object();
    if let Some(id) = object_id
        && active.contains(&id)
    {
        return Ok(());
    }
    let len = length_of(vm, host, target)?;
    if let Some(id) = object_id {
        active.push(id);
    }
    let result = write_join_parts(vm, host, target, len, COMMA, out, active);
    if object_id.is_some() {
        active.pop();
    }
    result
}

fn write_join_parts(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    len: u64,
    separator: Text<'_>,
    out: &mut TextBuilder,
    active: &mut Active,
) -> R<()> {
    let dense = target
        .as_object()
        .filter(|&id| vm.heap.kind_of(id) == ObjectKind::Array);
    let mut index = 0;
    while index < len {
        if let Some(id) = dense {
            let (next, work) = join::push_dense_run(&vm.heap, id, index, len, separator, out);
            vm.charge_work(work)?;
            if next != index {
                index = next;
                continue;
            }
        }
        let written = out.len();
        if index > 0 {
            out.push_text(separator);
        }
        let value = get_at(vm, host, target, index)?;
        append_join_element(vm, host, value, out, active)?;
        vm.charge_work((out.len() - written) as u64)?;
        index += 1;
    }
    Ok(())
}

pub(super) fn append_join_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    out: &mut TextBuilder,
    active: &mut Active,
) -> R<()> {
    if value.is_nullish() || out.push_primitive(&vm.heap.strings, value) {
        return Ok(());
    }
    if let Some(object_id) = value.as_object() {
        if vm.heap.kind_of(object_id) == ObjectKind::Array {
            return join_into(vm, host, value, out, active);
        }
        return append_object_text(vm, host, value, out, active);
    }
    let text = ops::to_string_value_with_host(vm, host, value)?;
    let Some(id) = text.as_string() else {
        return Err(err(ErrorKind::TypeError, "string conversion failed"));
    };
    out.push_string(&vm.heap.strings, id);
    Ok(())
}

fn append_object_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    out: &mut TextBuilder,
    active: &mut Active,
) -> R<()> {
    for atom in [Atom::TO_STRING, Atom::VALUE_OF] {
        let method = get_property(vm, host, value, atom)?;
        if !is_callable(vm, method) {
            continue;
        }
        let result = vm.call_value(method, value, &[], host)?;
        if result.is_object() {
            continue;
        }
        return append_join_element(vm, host, result, out, active);
    }
    Err(err(
        ErrorKind::TypeError,
        "cannot convert object to a string",
    ))
}

pub(super) fn to_rust_string(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<String> {
    if let Some(id) = value.as_object() {
        let mut out = TextBuilder::default();
        let mut active = Active::new();
        if vm.heap.kind_of(id) == ObjectKind::Array {
            join_into(vm, host, value, &mut out, &mut active)?;
        } else {
            append_object_text(vm, host, value, &mut out, &mut active)?;
        }
        return Ok(out.into_lossy_string());
    }
    if value.is_symbol() {
        return Err(err(
            ErrorKind::TypeError,
            "Cannot convert a Symbol value to a string",
        ));
    }
    to_text(vm, host, value)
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
        let start = normalize_index_u64(vm, host, arg(args, 0), len, 0)?;
        let delete_count = splice_delete_count(vm, host, args, len, start)?;
        let items: &[Value] = if args.len() > 2 { &args[2..] } else { &[] };
        let species = species_info(vm, host, this)?;
        let target = construct_species(vm, host, species, delete_count)?;
        if let Some(result) = target {
            vm.root_temp(result);
        }
        if target.is_none() && delete_count > u64::from(u32::MAX) {
            return Err(err(ErrorKind::RangeError, "Invalid array length"));
        }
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
    let capped = number.trunc().min(remaining as f64);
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
    let mut removed: Vec<Value> = Vec::new();
    for index in start..deleted_end {
        if has_at(vm, host, target_value, index)? {
            let value = get_at(vm, host, target_value, index)?;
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
    let new_len_u128 = u128::from(len) - u128::from(delete_count) + u128::from(item_count);
    if new_len_u128 > u128::from(MAX_SAFE_LENGTH_U64) {
        return Err(err(ErrorKind::TypeError, "Invalid array length"));
    }
    let new_len = new_len_u128 as u64;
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

pub(super) fn sort_array_like(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    comparator: Value,
    len: u64,
) -> R<()> {
    if len < 2 {
        return Ok(());
    }
    if comparator.is_undefined()
        && let Some(id) = charged_dense(vm, target, len * u64::from(64 - len.leading_zeros()))?
        && let Some((elements, mut kind)) = take_kind(vm, id)
    {
        if matches!(kind, ElementsKind::Sparse(_)) {
            restore_kind(vm, elements, kind);
        } else {
            root_kind_values(vm, &kind);
            let outcome = array_ops::sort_default_lex(&mut kind, vm);
            restore_kind(vm, elements, kind);
            match outcome {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(error) => return Err(error),
            }
        }
    }
    sort_generic(vm, host, target, comparator, len)
}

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
        if !comparator.is_undefined() && !is_callable(vm, comparator) {
            return Err(err(
                ErrorKind::TypeError,
                &format!(
                    "The comparison function must be either a function or undefined: {}",
                    crate::builtins::describe::value_text(vm, comparator)
                ),
            ));
        }
        let len = length_of(vm, host, this)?;
        sort_array_like(vm, host, this, comparator, len)?;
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
        vm.charge_work(end.saturating_sub(start))?;
        return array_from_kind(vm, sliced);
    }
    if end.saturating_sub(start) > MAX_ARRAY_MATERIALIZE_LEN {
        return Err(err(ErrorKind::RangeError, "Invalid array length"));
    }
    with_roots(vm, |vm| {
        vm.root_temp(target);
        let mut values: Vec<Value> = Vec::new();
        for index in start..end {
            if has_at(vm, host, target, index)? {
                let value = get_at(vm, host, target, index)?;
                vm.root_temp(value);
                values.push(value);
            } else {
                values.push(Value::EMPTY);
            }
        }
        make_array_owned(vm, values)
    })
}

fn from_index(vm: &mut Vm, host: Host<'_>, value: Value, len: u64) -> R<u64> {
    let relative = relative_index(vm, host, value, len)?;
    Ok(relative.clamp(0, len as i64) as u64)
}

fn hole_to_undefined(value: Value) -> Value {
    if value.is_empty() {
        Value::UNDEFINED
    } else {
        value
    }
}

fn same_value_zero(vm: &Vm, left: Value, right: Value) -> bool {
    if left.is_number() && right.is_number() {
        Value::same_value_zero(left, right)
    } else {
        ops::strict_eq_value(vm, left, right)
    }
}

#[rustfmt::skip]
fn dense_search(
    vm: &Vm,
    target: Value,
    search: Value,
    from: u64,
    len: u64,
    mode: IndexEqMode,
) -> Option<Option<u32>> {
    let id = target.as_object()?;
    if vm.heap.kind_of(id) != ObjectKind::Array || vm.heap.header(id).shape == ShapeId::DICT {
        return None;
    }
    let Ok(from32) = u32::try_from(from) else {
        return None;
    };
    let from = from32;
    if u64::from(crate::builtins::array_len(vm, id)) != len {
        return None;
    }
    let elements = vm.heap.elements_of(id)?;
    let kind = vm.heap.elements.get(elements)?;
    let found = match kind {
        ElementsKind::Sparse(_) => return None,
        ElementsKind::Empty => { if len != 0 { return None; } None }
        ElementsKind::PackedI32(_) | ElementsKind::PackedF64(_) => {
            array_ops::index_of_dense(kind, search, from, mode)
        }
        ElementsKind::PackedValues(data) => {
            let mut found = None;
            for (index, &value) in data.iter().enumerate().skip(from as usize) {
                // A prototype can have a value for a hole.
                if value.is_empty() {
                    return None;
                }
                if search_packed(vm, value, search, mode) {
                    found = Some(index as u32);
                    break;
                }
            }
            found
        }
    };
    Some(found)
}

fn search_packed(vm: &Vm, value: Value, search: Value, mode: IndexEqMode) -> bool {
    match mode {
        IndexEqMode::StrictEq => !value.is_empty() && ops::strict_eq_value(vm, value, search),
        IndexEqMode::SameValueZero => same_value_zero(vm, hole_to_undefined(value), search),
    }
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
        if let Some(found) = dense_search(vm, this, search, from, len, IndexEqMode::StrictEq) {
            vm.charge_work(found.map_or(len, |i| u64::from(i) + 1).saturating_sub(from))?;
            return Ok(found.map_or(Value::from_i32(-1), index_key));
        }
        for index in from..len {
            if !has_at(vm, host, this, index)? {
                continue;
            }
            let value = get_at(vm, host, this, index)?;
            if ops::strict_eq_value(vm, value, search) {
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
            if has_at(vm, host, this, index)? {
                let value = get_at(vm, host, this, index)?;
                if ops::strict_eq_value(vm, value, search) {
                    return Ok(index_key(index));
                }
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
        if let Some(found) = dense_search(vm, this, search, from, len, IndexEqMode::SameValueZero) {
            vm.charge_work(found.map_or(len, |i| u64::from(i) + 1).saturating_sub(from))?;
            return Ok(if found.is_some() { TRUE } else { FALSE });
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

pub(super) fn reversed(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let len = length_of(vm, host, this)?;
        if len > MAX_ARRAY_MATERIALIZE_LEN {
            return Err(err(ErrorKind::RangeError, "Invalid array length"));
        }
        let mut values: Vec<Value> = Vec::with_capacity(len.min(4096) as usize);
        for offset in 0..len {
            let value = get_at(vm, host, this, len - 1 - offset)?;
            vm.root_temp(value);
            values.push(value);
        }
        make_array_owned(vm, values)
    })
}

pub(super) fn sorted(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    let comparator = arg(args, 0);
    if !comparator.is_undefined() && !is_callable(vm, comparator) {
        return Err(err(
            ErrorKind::TypeError,
            &format!(
                "The comparison function must be either a function or undefined: {}",
                crate::builtins::describe::value_text(vm, comparator)
            ),
        ));
    }
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(comparator);
        let len = length_of(vm, host, this)?;
        if len > MAX_ARRAY_MATERIALIZE_LEN {
            return Err(err(ErrorKind::RangeError, "Invalid array length"));
        }
        let mut values: Vec<Value> = Vec::with_capacity(len.min(4096) as usize);
        let mut undefined_count: u64 = 0;
        for index in 0..len {
            let value = get_at(vm, host, this, index)?;
            if value.is_undefined() {
                undefined_count += 1;
            } else {
                vm.root_temp(value);
                values.push(value);
            }
        }
        sort_defined_values(vm, host, &mut values, comparator)?;
        values.resize(values.len() + undefined_count as usize, Value::UNDEFINED);
        make_array_owned(vm, values)
    })
}

pub(super) fn spliced(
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
        let start = normalize_index_u64(vm, host, arg(args, 0), len, 0)?;
        let delete_count = splice_delete_count(vm, host, args, len, start)?;
        let items: &[Value] = if args.len() > 2 { &args[2..] } else { &[] };
        let item_count = items.len() as u64;
        let new_len_u128 = u128::from(len) - u128::from(delete_count) + u128::from(item_count);
        if new_len_u128 > u128::from(MAX_SAFE_LENGTH_U64) {
            return Err(err(ErrorKind::TypeError, "Invalid array length"));
        }
        let new_len_u64 = new_len_u128 as u64;
        if new_len_u64 > MAX_ARRAY_MATERIALIZE_LEN {
            return Err(err(ErrorKind::RangeError, "Invalid array length"));
        }
        let new_len = new_len_u64 as u32;
        let mut values: Vec<Value> = Vec::with_capacity(new_len.min(4096) as usize);
        for index in 0..start {
            let value = get_at(vm, host, this, index)?;
            vm.root_temp(value);
            values.push(value);
        }
        for &item in items {
            vm.root_temp(item);
            values.push(item);
        }
        let tail_start = start + delete_count;
        for index in tail_start..len {
            let value = get_at(vm, host, this, index)?;
            vm.root_temp(value);
            values.push(value);
        }
        make_array_owned(vm, values)
    })
}

pub(super) fn with_index(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let len = length_of(vm, host, this)?;
        let relative = relative_index(vm, host, arg(args, 0), len)?;
        if relative < 0 || relative >= len as i64 {
            return Err(err(ErrorKind::RangeError, "invalid array index"));
        }
        if len > MAX_ARRAY_MATERIALIZE_LEN {
            return Err(err(ErrorKind::RangeError, "Invalid array length"));
        }
        let value = arg(args, 1);
        vm.root_temp(value);
        let mut values: Vec<Value> = Vec::with_capacity(len.min(4096) as usize);
        for index in 0..len {
            let element = if index == relative as u64 {
                value
            } else {
                get_at(vm, host, this, index)?
            };
            vm.root_temp(element);
            values.push(element);
        }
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
        let proto_atom = Atom::ARRAY_ITER_PROTO;
        let proto_value = get_property(vm, host, Value::from_object(array_proto), proto_atom)?;
        let id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class2,
            ShapeId::EMPTY,
            proto_value.as_object(),
        );
        let iterator = Value::from_object(id);
        vm.root_temp(iterator);
        let target_slot = Atom::ARRAY_ITER_TARGET;
        let index_slot = Atom::ARRAY_ITER_INDEX;
        let kind_slot = Atom::ARRAY_ITER_KIND;
        // Other attributes would turn the iterator into a dictionary. No script sees the fields.
        let flags = PropertyFlags::DEFAULT;
        crate::builtins::object::define_data(vm, id, target_slot, this, flags)?;
        crate::builtins::object::define_data(vm, id, index_slot, Value::from_i32(0), flags)?;
        crate::builtins::object::define_data(vm, id, kind_slot, Value::from_i32(kind), flags)?;
        let shape = vm.heap.header(id).shape;
        vm.intrinsics.array_iterator_shape = (shape != ShapeId::DICT).then_some(shape);
        Ok(iterator)
    })
}

pub(super) fn keys(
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

pub(super) fn entries(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    make_array_iterator(vm, host, this, 2)
}

pub(super) fn iter_self(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    Ok(this)
}

pub(super) fn iter_next(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let item = iterator_step(vm, host, this)?;
    crate::vm::make_iter_result(vm, item.unwrap_or(Value::UNDEFINED), item.is_none())
}

/// Creates the iterator that a loop over `array` would have at `position`.
pub(crate) fn iterator_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    array: Value,
    position: i32,
) -> R<Value> {
    let iterator = make_array_iterator(vm, host, array, 1)?;
    let slot = Atom::ARRAY_ITER_INDEX;
    set_property(vm, host, iterator, slot, Value::from_i32(position), false)?;
    Ok(iterator)
}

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

/// Advances an array iterator and returns its next value, or `None` at the end.
pub(crate) fn iterator_step(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> R<Option<Value>> {
    if let Some(value) = step_in_place(vm, this)? {
        return Ok(Some(value));
    }
    with_roots(vm, |vm| {
        vm.root_temp(this);
        super::iter_slots::require_own_iterator_slots(vm, this)?;
        let kind_slot = Atom::ARRAY_ITER_KIND;
        let kind_value = get_property(vm, host, this, kind_slot)?;
        let Some(kind) = kind_value.as_i32() else {
            return Err(err(
                ErrorKind::TypeError,
                "Array Iterator next called on incompatible receiver",
            ));
        };
        let target_slot = Atom::ARRAY_ITER_TARGET;
        let target = get_property(vm, host, this, target_slot)?;
        if target.is_undefined() {
            return Ok(None);
        }
        vm.root_temp(target);
        let len = match crate::builtins::typed_array::view::iteration_length(vm, target)? {
            Some(len) => len,
            None => length_of(vm, host, target)?,
        };
        let index_slot = Atom::ARRAY_ITER_INDEX;
        let index_value = get_property(vm, host, this, index_slot)?;
        let index = to_length(vm, host, index_value)?;
        if index >= len {
            let _ = set_property(vm, host, this, target_slot, Value::UNDEFINED, false)?;
            return Ok(None);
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
        Ok(Some(value))
    })
}
