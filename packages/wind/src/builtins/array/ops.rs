// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Join formatting, splice and sort, searching, ES2023 copies, and iterators.

use core::cmp::Ordering;

use super::array_ops::IndexEqMode;
use super::*;
use crate::builtins::{append_string_utf8, err, fresh_object, make_array, sval, to_str, to_text};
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
        return to_str(vm, value);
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
    let separator_id = if separator.is_undefined() {
        None
    } else {
        Some(to_string_id_value(vm, host, separator)?)
    };
    let text = join_to_string(vm, host, target, separator_id)?;
    Ok(sval(vm, &text))
}

pub(super) fn join_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    separator: Option<StringId>,
) -> R<String> {
    let mut out = String::new();
    let mut active = Vec::new();
    join_into(vm, host, target, separator, &mut out, &mut active)?;
    Ok(out)
}

fn join_into(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    separator: Option<StringId>,
    out: &mut String,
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
    let result = write_join_parts(vm, host, target, len, separator, out, active);
    if object_id.is_some() {
        active.pop();
    }
    result
}

fn write_join_parts(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    len: u32,
    separator: Option<StringId>,
    out: &mut String,
    active: &mut Vec<ObjectId>,
) -> R<()> {
    for index in 0..len {
        if index > 0 {
            match separator {
                Some(seed) => append_string_utf8(&vm.heap.strings, seed, out),
                None => out.push(','),
            }
        }
        let value = get_at(vm, host, target, index)?;
        append_join_element(vm, host, value, out, active)?;
    }
    Ok(())
}

pub(super) fn append_join_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    out: &mut String,
    active: &mut Vec<ObjectId>,
) -> R<()> {
    if value.is_nullish() {
        return Ok(());
    }
    if let Some(id) = value.as_string() {
        append_string_utf8(&vm.heap.strings, id, out);
        return Ok(());
    }
    if let Some(object_id) = value.as_object() {
        if vm.heap.kind_of(object_id) == ObjectKind::Array {
            return join_into(vm, host, value, None, out, active);
        }
        return append_object_text(vm, host, value, out, active);
    }
    let text = ops::to_string_value(vm, value)?;
    let Some(id) = text.as_string() else {
        return Err(err(ErrorKind::TypeError, "string conversion failed"));
    };
    append_string_utf8(&vm.heap.strings, id, out);
    Ok(())
}

fn append_object_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    out: &mut String,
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
        if vm.heap.kind_of(id) == ObjectKind::Array {
            return join_to_string(vm, host, value, None);
        }
        let mut out = String::new();
        let mut active = Vec::new();
        append_object_text(vm, host, value, &mut out, &mut active)?;
        return Ok(out);
    }
    if value.is_symbol() {
        return Err(err(
            ErrorKind::TypeError,
            "cannot convert a Symbol value to a string",
        ));
    }
    to_text(vm, value)
}

pub(super) fn splice(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    if args.is_empty() {
        return make_array(vm, &[]);
    }
    with_roots(vm, |vm| {
        vm.root_temp(this);
        root_args(vm, args);
        let len = length_of(vm, host, this)?;
        let start = normalize_index(vm, arg(args, 0), len, 0)?;
        let delete_count = splice_delete_count(vm, args, len, start)?;
        let items: &[Value] = if args.len() > 2 { &args[2..] } else { &[] };
        if let Some(id) = this
            .as_object()
            .filter(|&id| vm.heap.kind_of(id) == ObjectKind::Array)
            && let Some(elements) = vm.heap.elements_of(id)
        {
            let deleted = vm
                .heap
                .elements
                .get_mut(elements)
                .and_then(|kind| array_ops::splice_dense(kind, start, delete_count, items));
            if let Some(deleted) = deleted {
                return array_from_kind(vm, deleted);
            }
        }
        splice_generic(vm, host, this, len, start, delete_count, items)
    })
}

fn splice_delete_count(vm: &mut Vm, args: &[Value], len: u32, start: u32) -> R<u32> {
    let remaining = len - start;
    if args.len() < 2 || arg(args, 1).is_undefined() {
        return Ok(remaining);
    }
    let count_value = arg(args, 1);
    let number = if let Some(int) = count_value.as_i32() {
        f64::from(int)
    } else {
        to_num(vm, count_value)?
    };
    if number.is_nan() || number <= 0.0 {
        return Ok(0);
    }
    if number.is_infinite() {
        return Ok(remaining);
    }
    let capped = number.trunc().min(f64::from(remaining));
    Ok(capped as u32)
}

fn splice_generic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    len: u32,
    start: u32,
    delete_count: u32,
    items: &[Value],
) -> R<Value> {
    let deleted_end = start + delete_count;
    let mut removed: Vec<Value> = Vec::new();
    for index in start..deleted_end {
        if has_at(vm, host, target, index)? {
            let value = get_at(vm, host, target, index)?;
            vm.root_temp(value);
            removed.push(value);
        } else {
            removed.push(Value::EMPTY);
        }
    }
    let item_count = u32::try_from(items.len())
        .map_err(|_| err(ErrorKind::RangeError, "invalid array length"))?;
    let new_len_u64 = u64::from(len) - u64::from(delete_count) + u64::from(item_count);
    if new_len_u64 > u64::from(u32::MAX) {
        return Err(err(ErrorKind::RangeError, "invalid array length"));
    }
    let new_len = new_len_u64 as u32;
    if item_count < delete_count {
        let delta = delete_count - item_count;
        for index in deleted_end..len {
            copy_position(vm, host, target, index, index - delta)?;
        }
        for index in (new_len..len).rev() {
            delete_at(vm, host, target, index)?;
        }
    } else if item_count > delete_count {
        let delta = item_count - delete_count;
        let mut cursor = len;
        while cursor > deleted_end {
            cursor -= 1;
            copy_position(vm, host, target, cursor, cursor + delta)?;
        }
    }
    for (offset, &value) in items.iter().enumerate() {
        put_at(vm, host, target, start + offset as u32, value)?;
    }
    write_length(vm, host, target, new_len)?;
    make_array_owned(vm, removed)
}

pub(super) fn sort_array_like(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    comparator: Value,
) -> R<()> {
    if !comparator.is_undefined() && !is_callable(vm, comparator) {
        return Err(err(ErrorKind::TypeError, "comparator is not a function"));
    }
    if comparator.is_undefined()
        && let Some(id) = target
            .as_object()
            .filter(|&id| vm.heap.kind_of(id) == ObjectKind::Array)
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
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let comparator = arg(args, 0);
        vm.root_temp(comparator);
        sort_array_like(vm, host, this, comparator)?;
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
    let result = vm.call_value(comparator, Value::UNDEFINED, &[left, right], host)?;
    let number = to_num(vm, result)?;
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
    len: u32,
    values: &[Value],
) -> R<()> {
    if let Some(id) = target
        .as_object()
        .filter(|&id| vm.heap.kind_of(id) == ObjectKind::Array)
    {
        let mut full: Vec<Value> = Vec::with_capacity(len as usize);
        full.extend_from_slice(values);
        full.resize(len as usize, Value::EMPTY);
        crate::builtins::set_array_values(vm, id, &full);
        return Ok(());
    }
    for (index, &value) in values.iter().enumerate() {
        put_at(vm, host, target, index as u32, value)?;
    }
    for index in values.len() as u32..len {
        delete_at(vm, host, target, index)?;
    }
    Ok(())
}

pub(super) fn copy_all(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value) -> R<Value> {
    let len = length_of(vm, host, target)?;
    slice_to_array(vm, host, target, 0, len)
}

pub(super) fn slice_to_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    start: u32,
    end: u32,
) -> R<Value> {
    if let Some(id) = target
        .as_object()
        .filter(|&id| vm.heap.kind_of(id) == ObjectKind::Array)
        && let Some(sliced) = vm
            .heap
            .elements_of(id)
            .and_then(|elements| vm.heap.elements.get(elements))
            .and_then(|kind| array_ops::slice_dense(kind, start, end))
    {
        return array_from_kind(vm, sliced);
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

fn from_index(vm: &mut Vm, value: Value, len: u32) -> R<u32> {
    let relative = relative_index(vm, value, len)?;
    Ok(relative.clamp(0, i64::from(len)) as u32)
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

fn dense_search(
    vm: &Vm,
    target: Value,
    search: Value,
    from: u32,
    mode: IndexEqMode,
) -> Option<Option<u32>> {
    let id = target.as_object()?;
    if vm.heap.kind_of(id) != ObjectKind::Array {
        return None;
    }
    let elements = vm.heap.elements_of(id)?;
    let kind = vm.heap.elements.get(elements)?;
    let found = match kind {
        ElementsKind::Sparse(_) => return None,
        ElementsKind::Empty => None,
        ElementsKind::PackedI32(_) | ElementsKind::PackedF64(_) => {
            array_ops::index_of_dense(kind, search, from, mode)
        }
        ElementsKind::PackedValues(data) => {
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
    let len = length_of(vm, host, this)?;
    let index = relative_index(vm, arg(args, 0), len)?;
    if index < 0 || index >= i64::from(len) {
        return Ok(Value::UNDEFINED);
    }
    get_at(vm, host, this, index as u32)
}

pub(super) fn index_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let len = length_of(vm, host, this)?;
    if len == 0 {
        return Ok(Value::from_i32(-1));
    }
    let search = arg(args, 0);
    let from = from_index(vm, arg(args, 1), len)?;
    if let Some(found) = dense_search(vm, this, search, from, IndexEqMode::StrictEq) {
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
    let len = length_of(vm, host, this)?;
    if len == 0 {
        return Ok(Value::from_i32(-1));
    }
    let search = arg(args, 0);
    let start = if args.len() < 2 {
        i64::from(len) - 1
    } else {
        let relative = relative_index(vm, args[1], len)?;
        relative.min(i64::from(len) - 1)
    };
    if start < 0 {
        return Ok(Value::from_i32(-1));
    }
    let mut cursor = start;
    while cursor >= 0 {
        let index = cursor as u32;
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
    let len = length_of(vm, host, this)?;
    let search = arg(args, 0);
    let from = from_index(vm, arg(args, 1), len)?;
    if let Some(found) = dense_search(vm, this, search, from, IndexEqMode::SameValueZero) {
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
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let len = length_of(vm, host, this)?;
        let copy = slice_to_array(vm, host, this, 0, len)?;
        vm.root_temp(copy);
        crate::builtins::array::array_reverse(vm, host, copy, &[])
    })
}

pub(super) fn sorted(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let comparator = arg(args, 0);
    if !comparator.is_undefined() && !is_callable(vm, comparator) {
        return Err(err(ErrorKind::TypeError, "comparator is not a function"));
    }
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(comparator);
        let copy = copy_all(vm, host, this)?;
        vm.root_temp(copy);
        sort_array_like(vm, host, copy, comparator)?;
        Ok(copy)
    })
}

pub(super) fn spliced(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(this);
        root_args(vm, args);
        let copy = copy_all(vm, host, this)?;
        vm.root_temp(copy);
        let _ = splice(vm, host, copy, args)?;
        Ok(copy)
    })
}

pub(super) fn with_index(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let len = length_of(vm, host, this)?;
        let relative = relative_index(vm, arg(args, 0), len)?;
        if relative < 0 || relative >= i64::from(len) {
            return Err(err(ErrorKind::RangeError, "invalid array index"));
        }
        let value = arg(args, 1);
        vm.root_temp(value);
        let copy = copy_all(vm, host, this)?;
        vm.root_temp(copy);
        put_at(vm, host, copy, relative as u32, value)?;
        Ok(copy)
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

fn make_array_iterator(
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
        let proto_atom = Atom::from_symbol(ITER_PROTO_SLOT);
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
        let target_slot = Atom::from_symbol(ITER_TARGET_SLOT);
        let index_slot = Atom::from_symbol(ITER_INDEX_SLOT);
        let kind_slot = Atom::from_symbol(ITER_KIND_SLOT);
        set_property(vm, host, iterator, target_slot, this, false)?;
        set_property(vm, host, iterator, index_slot, Value::from_i32(0), false)?;
        set_property(vm, host, iterator, kind_slot, Value::from_i32(kind), false)?;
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
        let kind_slot = Atom::from_symbol(ITER_KIND_SLOT);
        let kind_value = get_property(vm, host, this, kind_slot)?;
        let Some(kind) = kind_value.as_i32() else {
            return Err(err(
                ErrorKind::TypeError,
                "Array Iterator next called on incompatible receiver",
            ));
        };
        let target_slot = Atom::from_symbol(ITER_TARGET_SLOT);
        let target = get_property(vm, host, this, target_slot)?;
        if target.is_undefined() {
            return make_iterator_result(vm, host, Value::UNDEFINED, true);
        }
        vm.root_temp(target);
        let len = length_of(vm, host, target)?;
        let index_slot = Atom::from_symbol(ITER_INDEX_SLOT);
        let index_value = get_property(vm, host, this, index_slot)?;
        let index = to_length(vm, index_value)?;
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
        let next_index = Value::from_number(f64::from(index + 1));
        let _ = set_property(vm, host, this, index_slot, next_index, false)?;
        make_iterator_result(vm, host, value, false)
    })
}
