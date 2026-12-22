// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Join formatting, splice and sort, searching, ES2023 copies, and iterators.

use core::cmp::Ordering;

use super::array_ops::IndexEqMode;
use super::*;
use super::join::{self, COMMA, JoinText, Sep};
use crate::builtins::{Host, err, fresh_object, make_array, to_str, to_text};
use crate::heap::{ElementsKind, ObjectKind, SlabClass};
use crate::value::{ObjectId, ShapeId, StringId, Value};
use crate::vm::{get_property, ops, set_property};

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
        let mut sep = JoinText::default();
        if separator.is_undefined() {
            sep.push_sep(COMMA);
        } else {
            let id = to_string_id_value(vm, host, separator)?;
            sep.push_string(&vm.heap.strings, id);
        }
        let mut out = JoinText::default();
        let mut active: Vec<ObjectId> = target.as_object().into_iter().collect();
        write_join_parts(vm, host, target, len, sep.as_sep(), &mut out, &mut active)?;
        Ok(out.finish(&mut vm.heap.strings))
    })
}

fn join_into(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    out: &mut JoinText,
    active: &mut Vec<ObjectId>,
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
    separator: Sep<'_>,
    out: &mut JoinText,
    active: &mut Vec<ObjectId>,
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
            out.push_sep(separator);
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
    out: &mut JoinText,
    active: &mut Vec<ObjectId>,
) -> R<()> {
    if out.push_plain(&vm.heap.strings, value) {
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
    out: &mut JoinText,
    active: &mut Vec<ObjectId>,
) -> R<()> {
    for name in ["toString", "valueOf"] {
        let atom = vm.atoms.intern(name);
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
        let mut out = JoinText::default();
        let mut active = Vec::new();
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
            "cannot convert a Symbol value to a string",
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
            return Err(err(ErrorKind::RangeError, "invalid array length"));
        }
        if target.is_none()
            && let (Ok(start32), Ok(delete32)) = (u32::try_from(start), u32::try_from(delete_count))
            && let Some(id) = charged_dense(vm, this, len + items.len() as u64)?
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
                let deleted = vm
                    .heap
                    .elements
                    .get_mut(elements)
                    .and_then(|kind| array_ops::splice_dense(kind, start32, delete32, items));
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
        return Err(err(ErrorKind::TypeError, "invalid array length"));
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
    if !comparator.is_undefined() && !is_callable(vm, comparator) {
        return Err(err(ErrorKind::TypeError, "comparator is not a function"));
    }
    if comparator.is_undefined()
        && let Some(id) = charged_dense(vm, target, len * u64::from(64 - len.leading_zeros()))?
        && let Some((elements, mut kind)) = take_kind(vm, id)
    {
        if matches!(kind, ElementsKind::Sparse(_)) {
            restore_kind(vm, elements, kind);
        } else {
            root_kind_values(vm, &kind);
            let outcome = array_ops::sort_default_lex(&mut kind, &mut vm.heap);
            restore_kind(vm, elements, kind);
            match outcome {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(error) => return Err(error),
            }
        }
    }
    sort_generic(vm, host, target, comparator)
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
            return Err(err(ErrorKind::TypeError, "comparator is not a function"));
        }
        let len = length_of(vm, host, this)?;
        sort_array_like(vm, host, this, comparator, len)?;
        Ok(this)
    })
}

fn sort_generic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    comparator: Value,
) -> R<()> {
    with_roots(vm, |vm| {
        vm.root_temp(target);
        let len = length_of(vm, host, target)?;
        let mut values: Vec<Value> = Vec::new();
        for index in 0..len {
            if has_at(vm, host, target, index)? {
                let value = get_at(vm, host, target, index)?;
                vm.root_temp(value);
                values.push(value);
            }
        }
        if comparator.is_undefined() {
            default_sort_values(vm, host, &mut values)?;
        } else {
            array_ops::sort_values_with(&mut values, |left, right| {
                compare_sort(vm, host, comparator, left, right)
            })?;
        }
        write_sorted_values(vm, host, target, len, &values)?;
        Ok(())
    })
}

fn default_sort_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    values: &mut Vec<Value>,
) -> R<()> {
    if values.len() < 2 {
        return Ok(());
    }
    let mut entries: Vec<(u8, Vec<u16>, Value)> = Vec::with_capacity(values.len());
    for &value in values.iter() {
        if value.is_undefined() {
            entries.push((1, Vec::new(), value));
        } else {
            let text = to_rust_string(vm, host, value)?;
            entries.push((0, text.encode_utf16().collect(), value));
        }
    }
    entries.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
    values.clear();
    for (_, _, value) in entries {
        values.push(value);
    }
    Ok(())
}

fn compare_sort(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    comparator: Value,
    left: Value,
    right: Value,
) -> R<Ordering> {
    vm.charge_work(ELEMENT_ACCESS_WORK)?;
    let this_arg = coerce_callback_this(vm, host, comparator, Value::UNDEFINED)?;
    let result = vm.call_value(comparator, this_arg, &[left, right], host)?;
    let number = to_num(vm, host, result)?;
    if number.is_nan() || number == 0.0 {
        return Ok(Ordering::Equal);
    }
    Ok(if number < 0.0 {
        Ordering::Less
    } else {
        Ordering::Greater
    })
}

fn write_sorted_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    len: u64,
    values: &[Value],
) -> R<()> {
    if let Some(id) = target
        .as_object()
        .filter(|&id| dense_mutable(vm, id) && !elements_have_holes(vm, id))
        && let Ok(len32) = u32::try_from(len)
    {
        let mut full: Vec<Value> = Vec::with_capacity(len32.min(4096) as usize);
        full.extend_from_slice(values);
        full.resize(len32.min(MAX_DENSE_ARRAY_LEN) as usize, Value::EMPTY);
        crate::builtins::set_array_values(vm, id, &full);
        return Ok(());
    }
    for (index, &value) in values.iter().enumerate() {
        put_at(vm, host, target, index as u64, value)?;
    }
    for index in values.len() as u64..len {
        delete_at(vm, host, target, index)?;
    }
    Ok(())
}

pub(super) fn slice_to_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    start: u64,
    end: u64,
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
                if has_holes {
                    return None;
                }
                array_ops::slice_dense(kind, start32, end32)
            })
    {
        vm.charge_work(end.saturating_sub(start))?;
        return array_from_kind(vm, sliced);
    }
    if end.saturating_sub(start) > MAX_ARRAY_MATERIALIZE_LEN {
        return Err(err(ErrorKind::RangeError, "invalid array length"));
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
            if data.iter().any(|value| value.is_empty()) {
                return None;
            }
            data.iter()
                .enumerate()
                .skip(from as usize)
                .find_map(|(index, &value)| {
                    search_packed(vm, value, search, mode).then_some(index as u32)
                })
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
    let len = length_of(vm, host, this)?;
    let index = relative_index(vm, host, arg(args, 0), len)?;
    if index < 0 || index >= len as i64 {
        return Ok(Value::UNDEFINED);
    }
    get_at(vm, host, this, index as u64)
}

pub(super) fn index_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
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
}

pub(super) fn rindex(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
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
}

pub(super) fn includes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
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
            return Err(err(ErrorKind::RangeError, "invalid array length"));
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
        return Err(err(ErrorKind::TypeError, "comparator is not a function"));
    }
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(comparator);
        let len = length_of(vm, host, this)?;
        if len > MAX_ARRAY_MATERIALIZE_LEN {
            return Err(err(ErrorKind::RangeError, "invalid array length"));
        }
        let mut values: Vec<Value> = Vec::with_capacity(len.min(4096) as usize);
        for index in 0..len {
            let value = get_at(vm, host, this, index)?;
            vm.root_temp(value);
            values.push(value);
        }
        if comparator.is_undefined() {
            default_sort_values(vm, host, &mut values)?;
        } else {
            array_ops::sort_values_with(&mut values, |left, right| {
                compare_sort(vm, host, comparator, left, right)
            })?;
        }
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
            return Err(err(ErrorKind::TypeError, "invalid array length"));
        }
        let new_len_u64 = new_len_u128 as u64;
        if new_len_u64 > MAX_ARRAY_MATERIALIZE_LEN {
            return Err(err(ErrorKind::RangeError, "invalid array length"));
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
            return Err(err(ErrorKind::RangeError, "invalid array length"));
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

fn make_iterator_result(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    done: bool,
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(value);
        let id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class0,
            ShapeId::EMPTY,
            vm.intrinsics.object_proto,
        );
        let result = Value::from_object(id);
        vm.root_temp(result);
        let value_atom = vm.atoms.intern("value");
        let done_atom = vm.atoms.intern("done");
        let _ = set_property(vm, host, result, value_atom, value, false)?;
        let flag = if done { TRUE } else { FALSE };
        let _ = set_property(vm, host, result, done_atom, flag, false)?;
        Ok(result)
    })
}

#[rustfmt::skip]
pub(super) fn make_array_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    kind: i32,
) -> R<Value> {
    if this.is_nullish() {
        return Err(err(
            ErrorKind::TypeError,
            "cannot convert null or undefined to object",
        ));
    }
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let Some(array_proto) = vm.intrinsics.array_proto else {
            return Err(err(ErrorKind::InternalError, "missing Array.prototype"));
        };
        let proto_atom = hidden_iter_atom(vm, ITER_PROTO_SLOT);
        let proto_value = get_property(vm, host, Value::from_object(array_proto), proto_atom)?;
        let id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class0,
            ShapeId::EMPTY,
            proto_value.as_object(),
        );
        let iterator = Value::from_object(id);
        vm.root_temp(iterator);
        let target_slot = hidden_iter_atom(vm, ITER_TARGET_SLOT);
        let index_slot = hidden_iter_atom(vm, ITER_INDEX_SLOT);
        let kind_slot = hidden_iter_atom(vm, ITER_KIND_SLOT);
        crate::builtins::object::define_data(vm, id, target_slot, this, PropertyFlags::WRITABLE)?;
        crate::builtins::object::define_data(vm, id, index_slot, Value::from_i32(0), PropertyFlags::WRITABLE)?;
        crate::builtins::object::define_data(vm, id, kind_slot, Value::from_i32(kind), PropertyFlags::WRITABLE)?;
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
    with_roots(vm, |vm| {
        vm.root_temp(this);
        super::iter_slots::require_own_iterator_slots(vm, this)?;
        let kind_slot = hidden_iter_atom(vm, ITER_KIND_SLOT);
        let kind_value = get_property(vm, host, this, kind_slot)?;
        let Some(kind) = kind_value.as_i32() else {
            return Err(err(
                ErrorKind::TypeError,
                "Array Iterator next called on incompatible receiver",
            ));
        };
        let target_slot = hidden_iter_atom(vm, ITER_TARGET_SLOT);
        let target = get_property(vm, host, this, target_slot)?;
        if target.is_undefined() {
            return make_iterator_result(vm, host, Value::UNDEFINED, true);
        }
        vm.root_temp(target);
        let len = match crate::builtins::typed_array::view::iteration_length(vm, target)? {
            Some(len) => len,
            None => length_of(vm, host, target)?,
        };
        let index_slot = hidden_iter_atom(vm, ITER_INDEX_SLOT);
        let index_value = get_property(vm, host, this, index_slot)?;
        let index = to_length(vm, host, index_value)?;
        if index >= len {
            let _ = set_property(vm, host, this, target_slot, Value::UNDEFINED, false)?;
            return make_iterator_result(vm, host, Value::UNDEFINED, true);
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
        make_iterator_result(vm, host, value, false)
    })
}
