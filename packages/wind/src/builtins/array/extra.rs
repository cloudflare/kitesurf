// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Extended ES2025 `Array.prototype` methods, iterators, and change-by-copy APIs.

use super::ops;
use super::*;
use crate::builtins::{append_string_utf8, sval};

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
    let values_atom = vm.atoms.intern("values");
    let values_fn = vm.register_native(values_atom, ops::values);
    let _ = set_property(vm, host, proto_value, values_atom, values_fn, false);
    let _ = set_property(vm, host, proto_value, iterator_atom, values_fn, false);

    let iterator_proto = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class0,
        ShapeId::EMPTY,
        object_proto.or(vm.intrinsics.object_proto),
    );
    let iterator_proto_value = Value::from_object(iterator_proto);
    vm.root_temp(iterator_proto_value);
    let next_atom = vm.atoms.intern("next");
    let next_fn = vm.register_native(next_atom, ops::iter_next);
    let _ = set_property(vm, host, iterator_proto_value, next_atom, next_fn, false);
    let self_fn = vm.register_native(iterator_atom, ops::iter_self);
    let _ = set_property(
        vm,
        host,
        iterator_proto_value,
        iterator_atom,
        self_fn,
        false,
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
    index: u32,
) -> R<Option<Value>> {
    let value = get_at(vm, host, this, index)?;
    vm.root_temp(value);
    let key = index_key(index);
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
    let callback = arg(args, 0);
    require_callable(vm, callback)?;
    let this_arg = arg(args, 1);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(callback);
        vm.root_temp(this_arg);
        let len = length_of(vm, host, this)?;
        let mut cursor: i64 = if from_end { i64::from(len) - 1 } else { 0 };
        let step: i64 = if from_end { -1 } else { 1 };
        while cursor >= 0 && cursor < i64::from(len) {
            let index = cursor as u32;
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
    index: u32,
) -> R<Value> {
    let key = index_key(index);
    vm.call_value(callback, this_arg, &[value, key, this], host)
}

fn array_for_each(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let callback = arg(args, 0);
    require_callable(vm, callback)?;
    let this_arg = arg(args, 1);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(callback);
        vm.root_temp(this_arg);
        let len = length_of(vm, host, this)?;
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
    let callback = arg(args, 0);
    require_callable(vm, callback)?;
    let this_arg = arg(args, 1);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(callback);
        vm.root_temp(this_arg);
        let len = length_of(vm, host, this)?;
        let mut results = vec![Value::EMPTY; len as usize];
        for index in 0..len {
            if !has_at(vm, host, this, index)? {
                continue;
            }
            let value = get_at(vm, host, this, index)?;
            vm.root_temp(value);
            let mapped = invoke_callback(vm, host, callback, this_arg, this, value, index)?;
            vm.root_temp(mapped);
            results[index as usize] = mapped;
        }
        make_array_owned(vm, results)
    })
}

fn array_filter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let callback = arg(args, 0);
    require_callable(vm, callback)?;
    let this_arg = arg(args, 1);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(callback);
        vm.root_temp(this_arg);
        let len = length_of(vm, host, this)?;
        let mut results: Vec<Value> = Vec::new();
        for index in 0..len {
            if !has_at(vm, host, this, index)? {
                continue;
            }
            let value = get_at(vm, host, this, index)?;
            vm.root_temp(value);
            let keep = invoke_callback(vm, host, callback, this_arg, this, value, index)?;
            if to_bool(vm, keep) {
                results.push(value);
            }
        }
        make_array_owned(vm, results)
    })
}

fn array_every(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let callback = arg(args, 0);
    require_callable(vm, callback)?;
    let this_arg = arg(args, 1);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(callback);
        vm.root_temp(this_arg);
        let len = length_of(vm, host, this)?;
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
    let callback = arg(args, 0);
    require_callable(vm, callback)?;
    let this_arg = arg(args, 1);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(callback);
        vm.root_temp(this_arg);
        let len = length_of(vm, host, this)?;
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
    len: u32,
) -> R<(Value, u32)> {
    if args.len() > 1 {
        return Ok((args[1], 0));
    }
    let mut cursor = 0u32;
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
    len: u32,
) -> R<(Value, u32)> {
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
    let callback = arg(args, 0);
    require_callable(vm, callback)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(callback);
        let len = length_of(vm, host, this)?;
        let (mut acc, mut cursor) = reduce_initial(vm, host, this, args, len)?;
        vm.root_temp(acc);
        while cursor < len {
            if has_at(vm, host, this, cursor)? {
                let value = get_at(vm, host, this, cursor)?;
                vm.root_temp(value);
                let key = index_key(cursor);
                acc = vm.call_value(callback, Value::UNDEFINED, &[acc, value, key, this], host)?;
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
    let callback = arg(args, 0);
    require_callable(vm, callback)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(callback);
        let len = length_of(vm, host, this)?;
        let (mut acc, mut cursor) = reduce_right_initial(vm, host, this, args, len)?;
        vm.root_temp(acc);
        while cursor > 0 {
            cursor -= 1;
            if has_at(vm, host, this, cursor)? {
                let value = get_at(vm, host, this, cursor)?;
                vm.root_temp(value);
                let key = index_key(cursor);
                acc = vm.call_value(callback, Value::UNDEFINED, &[acc, value, key, this], host)?;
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
    let len = length_of(vm, host, source)?;
    for index in 0..len {
        if !has_at(vm, host, source, index)? {
            continue;
        }
        let value = get_at(vm, host, source, index)?;
        vm.root_temp(value);
        let nested = depth > 0 && is_array_object(vm, value);
        if nested {
            flatten_into(vm, host, value, depth - 1, level + 1, out)?;
        } else {
            out.push(value);
        }
    }
    Ok(())
}

fn array_flat(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let depth = flat_depth(vm, arg(args, 0))?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let mut out: Vec<Value> = Vec::new();
        flatten_into(vm, host, this, depth, 0, &mut out)?;
        make_array_owned(vm, out)
    })
}

fn array_flat_map(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let callback = arg(args, 0);
    require_callable(vm, callback)?;
    let this_arg = arg(args, 1);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(callback);
        vm.root_temp(this_arg);
        let len = length_of(vm, host, this)?;
        let mut out: Vec<Value> = Vec::new();
        for index in 0..len {
            if !has_at(vm, host, this, index)? {
                continue;
            }
            let value = get_at(vm, host, this, index)?;
            vm.root_temp(value);
            let mapped = invoke_callback(vm, host, callback, this_arg, this, value, index)?;
            vm.root_temp(mapped);
            if is_array_object(vm, mapped) {
                flatten_into(vm, host, mapped, 0, 0, &mut out)?;
            } else {
                out.push(mapped);
            }
        }
        make_array_owned(vm, out)
    })
}

fn array_slice(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let len = length_of(vm, host, this)?;
    let start = normalize_index(vm, arg(args, 0), len, 0)?;
    let end = normalize_index(vm, arg(args, 1), len, len)?;
    ops::slice_to_array(vm, host, this, start, end)
}

fn array_join(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let separator = arg(args, 0);
    ops::join_to_value(vm, host, this, separator)
}

fn array_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    if this.is_object() {
        let join_atom = vm.atoms.intern("join");
        let join_method = get_property(vm, host, this, join_atom)?;
        if is_callable(vm, join_method) {
            return vm.call_value(join_method, this, &[], host);
        }
    }
    Ok(sval(vm, object_tag(vm, this)))
}

fn object_tag(vm: &Vm, value: Value) -> &'static str {
    if is_array_object(vm, value) {
        return "[object Array]";
    }
    if value.is_string() {
        return "[object String]";
    }
    if value.is_number() {
        return "[object Number]";
    }
    if value.is_bool() {
        return "[object Boolean]";
    }
    "[object Object]"
}

fn array_to_locale_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let len = length_of(vm, host, this)?;
        let locale_atom = vm.atoms.intern("toLocaleString");
        let mut out = String::new();
        for index in 0..len {
            if index > 0 {
                out.push(',');
            }
            let value = get_at(vm, host, this, index)?;
            vm.root_temp(value);
            if value.is_nullish() {
                continue;
            }
            if value.is_object() {
                let method = get_property(vm, host, value, locale_atom)?;
                if is_callable(vm, method) {
                    let result = vm.call_value(method, value, &[], host)?;
                    vm.root_temp(result);
                    let text = ops::to_string_id_value(vm, host, result)?;
                    append_string_utf8(&vm.heap.strings, text, &mut out);
                    continue;
                }
            }
            let mut active = Vec::new();
            ops::append_join_element(vm, host, value, &mut out, &mut active)?;
        }
        Ok(sval(vm, &out))
    })
}

fn is_concat_spreadable(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, item: Value) -> R<bool> {
    let Some(id) = item.as_object() else {
        return Ok(false);
    };
    let is_array = vm.heap.kind_of(id) == ObjectKind::Array;
    let atom = symbol_property_atom(vm, host, "isConcatSpreadable", SYMBOL_CONCAT_SPREADABLE.0);
    let spread = get_property(vm, host, item, atom)?;
    if spread.is_undefined() {
        return Ok(is_array);
    }
    Ok(to_bool(vm, spread))
}

fn concat_item_into(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    item: Value,
    values: &mut Vec<Value>,
) -> R<()> {
    if !is_concat_spreadable(vm, host, item)? {
        if values.len() >= u32::MAX as usize {
            return Err(err(ErrorKind::RangeError, "invalid array length"));
        }
        values.push(item);
        return Ok(());
    }
    let len = length_of(vm, host, item)?;
    let total = values.len() as u64 + u64::from(len);
    if total > u64::from(u32::MAX) {
        return Err(err(ErrorKind::RangeError, "invalid array length"));
    }
    for index in 0..len {
        if has_at(vm, host, item, index)? {
            let value = get_at(vm, host, item, index)?;
            vm.root_temp(value);
            values.push(value);
        } else {
            values.push(Value::EMPTY);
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
    with_roots(vm, |vm| {
        vm.root_temp(this);
        root_args(vm, args);
        let mut values: Vec<Value> = Vec::new();
        concat_item_into(vm, host, this, &mut values)?;
        for &item in args {
            concat_item_into(vm, host, item, &mut values)?;
        }
        make_array_owned(vm, values)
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
            "3|false|true|false|3,,1|1,2,3|1,9,3|true|1,8,3"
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
}
