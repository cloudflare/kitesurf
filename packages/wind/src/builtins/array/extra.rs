// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Extended ES2025 `Array.prototype` methods, iterators, and change-by-copy APIs.

use super::format::{array_to_locale_string, array_to_string};
use super::ops;
use super::*;

const FLAT_MAX_DEPTH: u32 = 256;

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
    let proto_slot = Atom::from_symbol(ITER_PROTO_SLOT);
    let _ = set_property(
        vm,
        host,
        proto_value,
        proto_slot,
        iterator_proto_value,
        false,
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

fn flat_depth(vm: &mut Vm, value: Value) -> R<u32> {
    if value.is_undefined() {
        return Ok(1);
    }
    let number = if let Some(int) = value.as_i32() {
        f64::from(int)
    } else {
        to_num(vm, value)?
    };
    if number.is_nan() || number <= 0.0 {
        return Ok(0);
    }
    if number.is_infinite() {
        return Ok(u32::MAX);
    }
    Ok(number.trunc().min(f64::from(u32::MAX)) as u32)
}

fn flatten_into(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    len: u64,
    depth: u32,
    level: u32,
    out: &mut Vec<Value>,
) -> R<()> {
    if level > FLAT_MAX_DEPTH {
        return Err(err(
            ErrorKind::RangeError,
            "Maximum call stack size exceeded",
        ));
    }
    for index in 0..len {
        if !has_at(vm, host, source, index)? {
            continue;
        }
        let value = get_at(vm, host, source, index)?;
        vm.root_temp(value);
        let nested = depth > 0 && is_array_value(vm, host, value)?;
        if nested {
            let nested_len = length_of(vm, host, value)?;
            flatten_into(vm, host, value, nested_len, depth - 1, level + 1, out)?;
        } else {
            out.push(value);
        }
    }
    Ok(())
}

fn array_flat(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let this = to_object(vm, host, this)?;
    let depth = flat_depth(vm, arg(args, 0))?;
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
    let start = normalize_index_u64(vm, arg(args, 0), len, 0)?;
    let end = normalize_index_u64(vm, arg(args, 1), len, len)?;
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
mod tests {
    use super::*;
    use crate::error::ErrorKind;
    use crate::{DefaultHost, eval_fresh};

    fn eval(source: &str) -> String {
        eval_fresh(source).unwrap_or_else(|error| panic!("eval failed: {error}"))
    }
    #[test]
    fn dense_kinds_and_mutators_use_fast_paths() {
        assert_eq!(
            eval(
                "(function(){var a=[1,2,3]; a.push(4,5); var p=a.pop(); var s=a.shift(); var u=a.unshift(0); return [a.length,p,s,u,a.join(',')].join('|')})()"
            ),
            "4|5|1|4|0,2,3,4"
        );
        assert_eq!(eval("[1.5,0.5].sort().join(',')"), "0.5,1.5");
        assert_eq!(eval("[true,null,'x'].reverse().join(',')"), "x,,true");
        assert_eq!(
            eval("[10,2,1].sort(function(a,b){return a-b}).join(',')"),
            "1,2,10"
        );
        assert_eq!(eval("[3,1,20,10,2].sort().join(',')"), "1,10,2,20,3");
        assert_eq!(
            eval(
                "(function(){var a=[1,2,3,4,5]; var r=a.splice(1,2,9); return [r.join(','),a.join(',')].join('|')})()"
            ),
            "2,3|1,9,4,5"
        );
        assert_eq!(
            eval(
                "(function(){var a=[1,2,3,4,5]; a.fill(7,1,3); a.copyWithin(0,3); return a.join(',')})()"
            ),
            "4,5,7,4,5"
        );
    }
    #[test]
    fn sparse_holes_follow_property_semantics() {
        assert_eq!(
            eval(
                "(function(){var a=[1,,3]; var seen=[]; a.forEach(function(v,i){seen.push(i)}); var b=a.map(function(x){return x*2}); a.reverse(); return [a.hasOwnProperty(0),a.hasOwnProperty(1),a.hasOwnProperty(2),seen.join(','),b.length,b.hasOwnProperty(1),[1,,3].includes(undefined),[1,,3].indexOf(undefined),[1,,3].lastIndexOf(undefined)].join('|')})()"
            ),
            "true|false|true|0,2|3|false|true|-1|-1"
        );
        assert_eq!(
            eval(
                "(function(){var a=[,2,1,undefined]; a.sort(); return [a.length,Object.keys(a).join(','),a.join(',')].join(':')})()"
            ),
            "4:0,1,2:1,2,,"
        );
        assert_eq!(
            eval("[1,,3].filter(function(){return true}).join(',')"),
            "1,3"
        );
        assert_eq!(eval("[1,,3].slice(1).hasOwnProperty(0)"), "false");
        assert_eq!(eval("[1,,3].concat([4,,6]).join(',')"), "1,,3,4,,6");
    }
    #[test]
    fn generic_array_likes_and_conversions() {
        assert_eq!(
            eval(
                "(function(){var o={length:1,0:'a'}; var n=Array.prototype.push.call(o,'b'); Array.prototype.unshift.call(o,'z'); return [n,o.length,o[0],o[1],o[2]].join('|')})()"
            ),
            "2|3|z|a|b"
        );
        assert_eq!(
            eval(
                "Array.prototype.map.call({0:'a',1:'b',length:2},function(x){return x+'!'}).join(',')"
            ),
            "a!,b!"
        );
        assert_eq!(
            eval("Array.prototype.reduce.call({0:2,1:3,length:2},function(a,b){return a+b},0)"),
            "5"
        );
        assert_eq!(eval("Array.prototype.join.call('abc','-')"), "a-b-c");
        assert_eq!(eval("Array.from('abc').join(',')"), "a,b,c");
        assert_eq!(
            eval("Array.from({length:3},function(_,i){return i*2}).join(',')"),
            "0,2,4"
        );
        assert_eq!(eval("Array.of(1,2,3).join(',')"), "1,2,3");
        assert_eq!(
            eval("Array.isArray([])+':'+Array.isArray({})"),
            "true:false"
        );
        assert_eq!(eval("Array.from([1,,3]).join(',')"), "1,,3");
        assert_eq!(eval("new Array(3).length"), "3");
    }
    #[test]
    fn change_by_copy_methods_do_not_mutate() {
        assert_eq!(
            eval(
                "(function(){var a=[1,,3]; var r=a.toReversed(); var s=[3,1,2].toSorted(function(x,y){return x-y}); var p=a.toSpliced(1,1,9); var w=a.with(1,8); return [a.length,a.hasOwnProperty(1),r.hasOwnProperty(0),r.hasOwnProperty(1),r.join(','),s.join(','),p.join(','),w.hasOwnProperty(1),w.join(',')].join('|')})()"
            ),
            "3|false|true|true|3,,1|1,2,3|1,9,3|true|1,8,3"
        );
        assert_eq!(eval("[10,2,1].toSorted().join(',')"), "1,10,2");
    }
    #[test]
    fn iterators_join_and_formatting() {
        assert_eq!(
            eval(
                "(function(){var a=[10,20]; var it=a.values(); return [it.next().value,it.next().value,it.next().done].join(':')})()"
            ),
            "10:20:true"
        );
        assert_eq!(
            eval(
                "(function(){var it=[10,20].keys(); return [it.next().value,it.next().value].join(':')})()"
            ),
            "0:1"
        );
        assert_eq!(
            eval(
                "(function(){var r=[10].entries().next(); return [r.value[0],r.value[1],r.done].join(':')})()"
            ),
            "0:10:false"
        );
        assert_eq!(
            eval(
                "(function(){var it=Array.prototype.values.call('ab'); return it.next().value+it.next().value+it.next().done})()"
            ),
            "abtrue"
        );
        assert_eq!(eval("[[1,2],[3]].join('|')"), "1,2|3");
        assert_eq!(
            eval("(function(){var a=[1]; a.push(a); return a.join('-')})()"),
            "1-"
        );
        assert_eq!(eval("[1,null,undefined,false].join('-')"), "1---false");
        assert_eq!(eval("[1,,3].toLocaleString()"), "1,,3");
        assert_eq!(eval("[1,2].toString()"), "1,2");
    }
    #[test]
    fn symbol_iterator_aliases_values() {
        let snapshot = crate::RealmSnapshot::shared().expect("snapshot");
        let mut realm = snapshot.instantiate();
        let proto = Value::from_object(realm.intrinsics.array_proto.expect("array proto"));
        let atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_ITERATOR);
        let values_atom = realm.vm.atoms.intern("values");
        let mut host = DefaultHost;
        let vm = &mut realm.vm;
        let iter = get_property(vm, &mut host, proto, atom).expect("iterator method");
        let values = get_property(vm, &mut host, proto, values_atom).expect("values method");
        assert!(iter.is_object());
        assert_eq!(iter.to_bits(), values.to_bits());
    }
    #[test]
    fn callbacks_flat_and_errors() {
        assert_eq!(
            eval("[[1],[2],[3]].reduceRight(function(a,b){return a.concat(b)},[]).join(',')"),
            "3,2,1"
        );
        assert_eq!(eval("[1,[2,[3]]].flat(Infinity).join(',')"), "1,2,3");
        assert_eq!(
            eval(
                "(function(){var a=[1].flatMap(function(x){return [x,[x]]}); return a.length+':'+Array.isArray(a[1])})()"
            ),
            "2:true"
        );
        assert_eq!(
            eval(
                "(function(){var a=[{k:1,v:'a'},{k:1,v:'b'},{k:0,v:'c'}]; a.sort(function(x,y){return x.k-y.k}); return a.map(function(o){return o.v}).join('')})()"
            ),
            "cab"
        );
        for source in [
            "[].reduce(function(a,b){return a+b})",
            "[1,2].sort(null)",
            "[].map(1)",
            "[1].flatMap(3)",
            "Array.from({length:1}, 5)",
        ] {
            let error = eval_fresh(source).expect_err(source);
            assert_eq!(error.kind, ErrorKind::TypeError, "{source}");
        }
        for source in [
            "new Array(-1)",
            "new Array(4294967296)",
            "[1,2,3].with(3,0)",
        ] {
            let error = eval_fresh(source).expect_err(source);
            assert_eq!(error.kind, ErrorKind::RangeError, "{source}");
        }
    }
    const LOOPS: &str = crate::vm::FUEL_EXHAUSTED_MESSAGE;
    fn eval_with_fuel(source: &str, fuel: u64) -> (String, u64) {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.fuel = fuel;
        let text = match engine.eval_script(source) {
            Ok(text) => text,
            Err(error) => format!("{:?}: {}", error.kind, error.message),
        };
        (text, engine.realm().vm.fuel)
    }
    #[test]
    fn native_array_work_spends_back_edge_fuel() {
        let generic = "Array.prototype.fill.call({ length: 400 }, 0).length";
        assert_eq!(eval_with_fuel(generic, 1_000), ("400".to_owned(), 900));
        assert_eq!(eval_with_fuel(generic, u64::MAX).1, u64::MAX);
        let dense = "var a = 'x'.repeat(640).split(''); a.reverse(); a.fill('y'); a.indexOf('z')";
        assert_eq!(eval_with_fuel(dense, 1_000), ("-1".to_owned(), 880));
    }
    #[test]
    fn to_locale_string_forwards_locales_and_options() {
        let rows: &[(&str, &str)] = &[
            (
                "[0].toLocaleString('th-u-nu-thai',{minimumFractionDigits:3})",
                "๐.๐๐๐",
            ),
            (
                "(function(){var got=[];var spy={toLocaleString:function(){got.push(Array.prototype.slice.call(arguments));return 'ok'}};var u={};var a=[spy].toLocaleString(u,u);return a+'|'+got.length+'|'+(got[0][0]===u&&got[0][1]===u&&got[0].length===2)})()",
                "ok|1|true",
            ),
            (
                "(function(){var got=[];var spy={toLocaleString:function(){got.push(arguments.length);return 'x'}};[spy].toLocaleString('en',{},9);[spy].toLocaleString();return got.join(',')+'|'+[1,null,undefined,2].toLocaleString('en-US')})()",
                "2,2|1,,,2",
            ),
            ("[1234.5].toLocaleString('de-DE')", "1.234,5"),
            (
                "(function(){var o=Object.create(null);o.toLocaleString=function(){return 'custom'};return [o].toLocaleString()+[1,2].toLocaleString('en-US')})()",
                "custom1,2",
            ),
            (
                "(function(){var seen=[];var a=[{toLocaleString:function(l,o){seen.push(l,o);return 'A'}},null,undefined,{toLocaleString:function(l,o){seen.push(l,o);return 'B'}}];var r=a.toLocaleString('de-DE',{minimumFractionDigits:1});return r+'|'+seen.join(',')})()",
                "A,,,B|de-DE,[object Object],de-DE,[object Object]",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(eval(source), *expected, "{source}");
        }
    }
    #[test]
    fn exhausted_fuel_stops_unbounded_array_loops() {
        let exhausted = (format!("InternalError: {LOOPS}"), 0);
        for source in [
            "Array.prototype.indexOf.call({ length: 2 ** 53 - 1 }, 1)",
            "Array.prototype.shift.call({ length: 2 ** 53 - 1 })",
            "Array(2 ** 32 - 1).join('x'.repeat(1000))",
        ] {
            assert_eq!(eval_with_fuel(source, 1_000), exhausted, "{source}");
        }
        let caught = "var m; try { [].includes.call({ length: 2 ** 40 }, 1) } \
                      catch (e) { m = e.message } m";
        assert_eq!(eval_with_fuel(caught, 1_000).0, LOOPS);
    }
}
