// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Extended ES2025 `Array.prototype` methods, iterators, and change-by-copy APIs.

use super::format::{array_to_locale_string, array_to_string};
use super::ops;
use super::*;

pub(super) fn install_extra(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    array_proto: ObjectId,
    object_proto: Option<ObjectId>,
    iterator_atom: Atom,
) {
    let proto_value = Value::from_object(array_proto);
    method(vm, host, proto_value, "at", ops::at);
    method(vm, host, proto_value, "indexOf", ops::index_of);
    method(vm, host, proto_value, "lastIndexOf", ops::rindex);
    method(vm, host, proto_value, "includes", ops::includes);
    method(vm, host, proto_value, "find", array_find);
    method(vm, host, proto_value, "findIndex", array_find_index);
    method(vm, host, proto_value, "findLast", array_find_last);
    method(
        vm,
        host,
        proto_value,
        "findLastIndex",
        array_find_last_index,
    );
    method(vm, host, proto_value, "forEach", array_for_each);
    method(vm, host, proto_value, "map", array_map);
    method(vm, host, proto_value, "filter", array_filter);
    method(vm, host, proto_value, "every", array_every);
    method(vm, host, proto_value, "some", array_some);
    method(vm, host, proto_value, "reduce", array_reduce);
    method(vm, host, proto_value, "reduceRight", array_reduce_right);
    method(vm, host, proto_value, "flat", array_flat);
    method(vm, host, proto_value, "flatMap", array_flat_map);
    method(vm, host, proto_value, "concat", array_concat);
    method(vm, host, proto_value, "slice", array_slice);
    method(vm, host, proto_value, "join", array_join);
    method(vm, host, proto_value, "toString", array_to_string);
    method(
        vm,
        host,
        proto_value,
        "toLocaleString",
        array_to_locale_string,
    );
    method(vm, host, proto_value, "toReversed", ops::reversed);
    method(vm, host, proto_value, "toSorted", ops::sorted);
    method(vm, host, proto_value, "toSpliced", ops::spliced);
    method(vm, host, proto_value, "with", ops::with_index);
    method(vm, host, proto_value, "keys", ops::keys);
    method(vm, host, proto_value, "entries", ops::entries);
    method(vm, host, proto_value, "values", ops::values);
    let values_atom = vm.atoms.intern("values");
    let values_fn = match get_property(vm, host, proto_value, values_atom) {
        Ok(value) => value,
        Err(_) => return,
    };
    let _ = crate::builtins::object::define_data(
        vm,
        array_proto,
        iterator_atom,
        values_fn,
        PropertyFlags::WRITABLE | PropertyFlags::CONFIGURABLE,
    );

    let iterator_proto = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class0,
        ShapeId::EMPTY,
        object_proto.or(vm.intrinsics.object_proto),
    );
    let iterator_proto_value = Value::from_object(iterator_proto);
    vm.root_temp(iterator_proto_value);
    let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let tag_value = crate::builtins::sval(vm, "Array Iterator");
    let _ = crate::builtins::object::define_data(
        vm,
        iterator_proto,
        tag_atom,
        tag_value,
        PropertyFlags::CONFIGURABLE,
    );
    let next_atom = vm.atoms.intern("next");
    let next_fn = vm.register_native(next_atom, ops::iter_next);
    crate::builtins::object::set_function_meta(vm, next_fn, "next", 0);
    let _ = crate::builtins::object::define_data(
        vm,
        iterator_proto,
        next_atom,
        next_fn,
        PropertyFlags::WRITABLE | PropertyFlags::CONFIGURABLE,
    );
    let self_fn = vm.register_native(iterator_atom, ops::iter_self);
    crate::builtins::object::set_function_meta(vm, self_fn, "[Symbol.iterator]", 0);
    let _ = crate::builtins::object::define_data(
        vm,
        iterator_proto,
        iterator_atom,
        self_fn,
        PropertyFlags::WRITABLE | PropertyFlags::CONFIGURABLE,
    );
    let proto_slot = hidden_iter_atom(vm, ITER_PROTO_SLOT);
    let _ = crate::builtins::object::define_data(
        vm,
        array_proto,
        proto_slot,
        iterator_proto_value,
        PropertyFlags::NONE,
    );
}

fn find_match(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callback: Value,
    this_arg: Value,
    this: Value,
    index: u64,
) -> R<Option<Value>> {
    let value = get_at(vm, host, this, index)?;
    vm.root_temp(value);
    let key = index_key(index);
    let this_arg = coerce_callback_this(vm, host, callback, this_arg)?;
    let result = vm.call_value(callback, this_arg, &[value, key, this], host)?;
    if to_bool(vm, result) {
        return Ok(Some(value));
    }
    Ok(None)
}

fn find_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    from_end: bool,
    return_index: bool,
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    let callback = arg(args, 0);
    let this_arg = arg(args, 1);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(callback);
        vm.root_temp(this_arg);
        let len = length_of(vm, host, this)?;
        require_callable(vm, callback)?;
        let mut cursor: i64 = if from_end { len as i64 - 1 } else { 0 };
        let step: i64 = if from_end { -1 } else { 1 };
        while cursor >= 0 && cursor < len as i64 {
            let index = cursor as u64;
            if let Some(value) = find_match(vm, host, callback, this_arg, this, index)? {
                if return_index {
                    return Ok(index_key(index));
                }
                return Ok(value);
            }
            cursor += step;
        }
        Ok(if return_index {
            Value::from_i32(-1)
        } else {
            Value::UNDEFINED
        })
    })
}

fn array_find(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    find_impl(vm, host, this, args, false, false)
}

fn array_find_index(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    find_impl(vm, host, this, args, false, true)
}

fn array_find_last(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    find_impl(vm, host, this, args, true, false)
}

fn array_find_last_index(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    find_impl(vm, host, this, args, true, true)
}

fn invoke_callback(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callback: Value,
    this_arg: Value,
    this: Value,
    value: Value,
    index: u64,
) -> R<Value> {
    let key = index_key(index);
    let this_arg = coerce_callback_this(vm, host, callback, this_arg)?;
    vm.call_value(callback, this_arg, &[value, key, this], host)
}

fn array_for_each(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    let callback = arg(args, 0);
    let this_arg = arg(args, 1);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(callback);
        vm.root_temp(this_arg);
        let len = length_of(vm, host, this)?;
        require_callable(vm, callback)?;
        for index in 0..len {
            if !has_at(vm, host, this, index)? {
                continue;
            }
            let value = get_at(vm, host, this, index)?;
            vm.root_temp(value);
            let _ = invoke_callback(vm, host, callback, this_arg, this, value, index)?;
        }
        Ok(Value::UNDEFINED)
    })
}

fn array_map(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let this = to_object(vm, host, this)?;
    let callback = arg(args, 0);
    let this_arg = arg(args, 1);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(callback);
        vm.root_temp(this_arg);
        let len = length_of(vm, host, this)?;
        require_callable(vm, callback)?;
        let species = species_info(vm, host, this)?;
        let target = construct_species(vm, host, species, len)?;
        if target.is_none() && len > MAX_ARRAY_MATERIALIZE_LEN {
            return Err(err(ErrorKind::RangeError, "invalid array length"));
        }
        if let Some(value) = target {
            vm.root_temp(value);
        }
        let mut results = if target.is_none() {
            let mut results: Vec<Value> = Vec::new();
            results
                .try_reserve_exact(len as usize)
                .map_err(|_| err(ErrorKind::RangeError, "invalid array length"))?;
            results.resize(len as usize, Value::EMPTY);
            results
        } else {
            Vec::new()
        };
        for index in 0..len {
            if !has_at(vm, host, this, index)? {
                continue;
            }
            let value = get_at(vm, host, this, index)?;
            vm.root_temp(value);
            let mapped = invoke_callback(vm, host, callback, this_arg, this, value, index)?;
            vm.root_temp(mapped);
            match target {
                Some(result) => {
                    create_data_property_or_throw(vm, host, result, index, mapped)?;
                }
                None => results[index as usize] = mapped,
            }
        }
        match target {
            Some(result) => Ok(result),
            None => make_array_owned(vm, results),
        }
    })
}

fn array_filter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    let callback = arg(args, 0);
    let this_arg = arg(args, 1);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(callback);
        vm.root_temp(this_arg);
        let len = length_of(vm, host, this)?;
        require_callable(vm, callback)?;
        let species = species_info(vm, host, this)?;
        let target = construct_species(vm, host, species, 0)?;
        if let Some(value) = target {
            vm.root_temp(value);
        }
        let mut results: Vec<Value> = Vec::new();
        let mut count = 0u64;
        for index in 0..len {
            if !has_at(vm, host, this, index)? {
                continue;
            }
            let value = get_at(vm, host, this, index)?;
            vm.root_temp(value);
            let keep = invoke_callback(vm, host, callback, this_arg, this, value, index)?;
            if to_bool(vm, keep) {
                match target {
                    Some(result) => {
                        create_data_property_or_throw(vm, host, result, count, value)?;
                        count += 1;
                    }
                    None => results.push(value),
                }
            }
        }
        match target {
            Some(result) => Ok(result),
            None => make_array_owned(vm, results),
        }
    })
}

fn array_every(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let this = to_object(vm, host, this)?;
    let callback = arg(args, 0);
    let this_arg = arg(args, 1);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(callback);
        vm.root_temp(this_arg);
        let len = length_of(vm, host, this)?;
        require_callable(vm, callback)?;
        for index in 0..len {
            if !has_at(vm, host, this, index)? {
                continue;
            }
            let value = get_at(vm, host, this, index)?;
            vm.root_temp(value);
            let result = invoke_callback(vm, host, callback, this_arg, this, value, index)?;
            if !to_bool(vm, result) {
                return Ok(FALSE);
            }
        }
        Ok(TRUE)
    })
}

fn array_some(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let this = to_object(vm, host, this)?;
    let callback = arg(args, 0);
    let this_arg = arg(args, 1);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(callback);
        vm.root_temp(this_arg);
        let len = length_of(vm, host, this)?;
        require_callable(vm, callback)?;
        for index in 0..len {
            if !has_at(vm, host, this, index)? {
                continue;
            }
            let value = get_at(vm, host, this, index)?;
            vm.root_temp(value);
            let result = invoke_callback(vm, host, callback, this_arg, this, value, index)?;
            if to_bool(vm, result) {
                return Ok(TRUE);
            }
        }
        Ok(FALSE)
    })
}

fn reduce_initial(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    len: u64,
) -> R<(Value, u64)> {
    if args.len() > 1 {
        return Ok((args[1], 0));
    }
    let mut cursor = 0u64;
    while cursor < len && !has_at(vm, host, this, cursor)? {
        cursor += 1;
    }
    if cursor >= len {
        return Err(err(
            ErrorKind::TypeError,
            "Reduce of empty array with no initial value",
        ));
    }
    Ok((get_at(vm, host, this, cursor)?, cursor + 1))
}

fn reduce_right_initial(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    len: u64,
) -> R<(Value, u64)> {
    if args.len() > 1 {
        return Ok((args[1], len));
    }
    let mut cursor = len;
    while cursor > 0 {
        cursor -= 1;
        if has_at(vm, host, this, cursor)? {
            return Ok((get_at(vm, host, this, cursor)?, cursor));
        }
    }
    Err(err(
        ErrorKind::TypeError,
        "Reduce of empty array with no initial value",
    ))
}

fn array_reduce(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    let callback = arg(args, 0);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(callback);
        let len = length_of(vm, host, this)?;
        require_callable(vm, callback)?;
        let (mut acc, mut cursor) = reduce_initial(vm, host, this, args, len)?;
        vm.root_temp(acc);
        while cursor < len {
            if has_at(vm, host, this, cursor)? {
                let value = get_at(vm, host, this, cursor)?;
                vm.root_temp(value);
                let key = index_key(cursor);
                let this_arg = coerce_callback_this(vm, host, callback, Value::UNDEFINED)?;
                acc = vm.call_value(callback, this_arg, &[acc, value, key, this], host)?;
                vm.root_temp(acc);
            }
            cursor += 1;
        }
        Ok(acc)
    })
}

fn array_reduce_right(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    let callback = arg(args, 0);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(callback);
        let len = length_of(vm, host, this)?;
        require_callable(vm, callback)?;
        let (mut acc, mut cursor) = reduce_right_initial(vm, host, this, args, len)?;
        vm.root_temp(acc);
        while cursor > 0 {
            cursor -= 1;
            if has_at(vm, host, this, cursor)? {
                let value = get_at(vm, host, this, cursor)?;
                vm.root_temp(value);
                let key = index_key(cursor);
                let this_arg = coerce_callback_this(vm, host, callback, Value::UNDEFINED)?;
                acc = vm.call_value(callback, this_arg, &[acc, value, key, this], host)?;
                vm.root_temp(acc);
            }
        }
        Ok(acc)
    })
}

fn flat_depth(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<u32> {
    if value.is_undefined() {
        return Ok(1);
    }
    let number = if let Some(int) = value.as_i32() {
        f64::from(int)
    } else {
        to_num(vm, host, value)?
    };
    if number.is_nan() || number <= 0.0 {
        return Ok(0);
    }
    if number.is_infinite() {
        return Ok(u32::MAX);
    }
    Ok(number.trunc().min(f64::from(u32::MAX)) as u32)
}

struct FlatFrame {
    source: Value,
    len: u64,
    depth: u32,
    next: u64,
}

fn flatten_into(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    len: u64,
    depth: u32,
    _level: u32,
    out: &mut Vec<Value>,
) -> R<()> {
    let mut stack = vec![FlatFrame {
        source,
        len,
        depth,
        next: 0,
    }];
    while let Some(top) = stack.last_mut() {
        if top.next >= top.len {
            stack.pop();
            continue;
        }
        let index = top.next;
        top.next += 1;
        let current = top.source;
        let remaining = top.depth;
        if !has_at(vm, host, current, index)? {
            continue;
        }
        let value = get_at(vm, host, current, index)?;
        vm.root_temp(value);
        if remaining > 0 && is_array_value(vm, host, value)? {
            let nested_len = length_of(vm, host, value)?;
            stack.push(FlatFrame {
                source: value,
                len: nested_len,
                depth: remaining - 1,
                next: 0,
            });
        } else {
            out.push(value);
        }
    }
    Ok(())
}

fn array_flat(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let this = to_object(vm, host, this)?;
    let depth = flat_depth(vm, host, arg(args, 0))?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let len = length_of(vm, host, this)?;
        let species = species_info(vm, host, this)?;
        let target = construct_species(vm, host, species, 0)?;
        if let Some(value) = target {
            vm.root_temp(value);
        }
        let mut out: Vec<Value> = Vec::new();
        flatten_into(vm, host, this, len, depth, 0, &mut out)?;
        match target {
            Some(result) => {
                define_values(vm, host, result, &out, 0)?;
                Ok(result)
            }
            None => make_array_owned(vm, out),
        }
    })
}

fn array_flat_map(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    let callback = arg(args, 0);
    let this_arg = arg(args, 1);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(callback);
        vm.root_temp(this_arg);
        let len = length_of(vm, host, this)?;
        require_callable(vm, callback)?;
        let species = species_info(vm, host, this)?;
        let target = construct_species(vm, host, species, 0)?;
        if let Some(value) = target {
            vm.root_temp(value);
        }
        let mut out: Vec<Value> = Vec::new();
        for index in 0..len {
            if !has_at(vm, host, this, index)? {
                continue;
            }
            let value = get_at(vm, host, this, index)?;
            vm.root_temp(value);
            let mapped = invoke_callback(vm, host, callback, this_arg, this, value, index)?;
            vm.root_temp(mapped);
            if is_array_value(vm, host, mapped)? {
                let mapped_len = length_of(vm, host, mapped)?;
                flatten_into(vm, host, mapped, mapped_len, 0, 0, &mut out)?;
            } else {
                out.push(mapped);
            }
        }
        match target {
            Some(result) => {
                define_values(vm, host, result, &out, 0)?;
                Ok(result)
            }
            None => make_array_owned(vm, out),
        }
    })
}

fn array_slice(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let this = to_object(vm, host, this)?;
    let len = length_of(vm, host, this)?;
    let start = normalize_index_u64(vm, host, arg(args, 0), len, 0)?;
    let end = normalize_index_u64(vm, host, arg(args, 1), len, len)?;
    let count = end.saturating_sub(start);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let species = species_info(vm, host, this)?;
        let target = construct_species(vm, host, species, count)?;
        if let Some(result) = target {
            vm.root_temp(result);
            for index in start..end {
                if !has_at(vm, host, this, index)? {
                    continue;
                }
                let element = get_at(vm, host, this, index)?;
                vm.root_temp(element);
                create_data_property_or_throw(vm, host, result, index - start, element)?;
            }
            return Ok(result);
        }
        if count > u64::from(u32::MAX) {
            return Err(err(ErrorKind::RangeError, "invalid array length"));
        }
        ops::slice_to_array(vm, host, this, start, end)
    })
}

fn array_join(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let this = to_object(vm, host, this)?;
    let separator = arg(args, 0);
    ops::join_to_value(vm, host, this, separator)
}

fn is_concat_spreadable(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, item: Value) -> R<bool> {
    if !item.is_object() {
        return Ok(false);
    }
    let atom = symbol_property_atom(vm, host, "isConcatSpreadable", SYMBOL_CONCAT_SPREADABLE.0);
    let spread = get_property(vm, host, item, atom)?;
    if !spread.is_undefined() {
        return Ok(to_bool(vm, spread));
    }
    is_array_value(vm, host, item)
}

fn concat_store(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Option<Value>,
    values: &mut Vec<Value>,
    next: &mut u64,
    value: Value,
    hole: bool,
) -> R<()> {
    match target {
        Some(result) => {
            if !hole {
                vm.root_temp(value);
                create_data_property_or_throw(vm, host, result, *next, value)?;
            }
        }
        None => {
            if hole {
                values.push(Value::EMPTY);
            } else {
                values.push(value);
            }
        }
    }
    *next = next
        .checked_add(1)
        .ok_or_else(|| err(ErrorKind::TypeError, "invalid array length"))?;
    Ok(())
}

fn concat_item_into(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    item: Value,
    target: Option<Value>,
    values: &mut Vec<Value>,
    next: &mut u64,
) -> R<()> {
    if !is_concat_spreadable(vm, host, item)? {
        return concat_store(vm, host, target, values, next, item, false);
    }
    let len = length_of(vm, host, item)?;
    if u128::from(*next) + u128::from(len) > u128::from(MAX_SAFE_LENGTH_U64) {
        return Err(err(ErrorKind::TypeError, "invalid array length"));
    }
    if target.is_none()
        && let Some(kind) = dense_concat_kind(vm, item, len)
    {
        match kind {
            ElementsKind::PackedValues(data) => values.extend_from_slice(data),
            ElementsKind::PackedI32(data) => {
                values.extend(data.iter().map(|&value| Value::from_i32(value)));
            }
            ElementsKind::PackedF64(data) => {
                values.extend(data.iter().map(|&value| Value::from_f64(value)));
            }
            _ => {}
        }
        *next = next
            .checked_add(len)
            .ok_or_else(|| err(ErrorKind::TypeError, "invalid array length"))?;
        return Ok(());
    }
    for index in 0..len {
        if has_at(vm, host, item, index)? {
            let value = get_at(vm, host, item, index)?;
            concat_store(vm, host, target, values, next, value, false)?;
        } else {
            concat_store(vm, host, target, values, next, Value::EMPTY, true)?;
        }
    }
    Ok(())
}

fn dense_concat_kind(vm: &Vm, item: Value, len: u64) -> Option<&ElementsKind> {
    let id = item.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array || header.shape != ShapeId::DENSE_ARRAY {
        return None;
    }
    let kind = vm.heap.elements.get(header.elements?)?;
    if u64::from(kind.len()) != len {
        return None;
    }
    match kind {
        ElementsKind::PackedValues(data) if data.iter().any(|value| value.is_empty()) => None,
        ElementsKind::Sparse(_) | ElementsKind::Empty => None,
        _ => Some(kind),
    }
}

fn array_concat(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        root_args(vm, args);
        if let Some(joined) = super::concat::concat_plain(vm, this, args) {
            return Ok(joined);
        }
        let species = species_info(vm, host, this)?;
        let target = construct_species(vm, host, species, 0)?;
        if let Some(value) = target {
            vm.root_temp(value);
        }
        let mut values: Vec<Value> = Vec::new();
        let mut next = 0u64;
        concat_item_into(vm, host, this, target, &mut values, &mut next)?;
        for &item in args {
            concat_item_into(vm, host, item, target, &mut values, &mut next)?;
        }
        match target {
            Some(result) => {
                write_length(vm, host, result, next)?;
                Ok(result)
            }
            None => make_array_owned(vm, values),
        }
    })
}

#[cfg(test)]
mod tests;
