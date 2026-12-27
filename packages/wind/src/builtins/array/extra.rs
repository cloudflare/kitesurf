// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Extended ES2025 `Array.prototype` methods, iterators, and change-by-copy APIs.

use super::format::{array_to_locale_string, array_to_string};
use super::ops;
use super::*;

const ARRAY_PROTO_EXTRA_METHODS: &[MethodSpec] = &[
    MethodSpec::direct("at", ops::at),
    MethodSpec::direct("indexOf", ops::index_of),
    MethodSpec::direct("lastIndexOf", ops::rindex),
    MethodSpec::direct("includes", ops::includes),
    MethodSpec::direct("find", array_find),
    MethodSpec::direct("findIndex", array_find_index),
    MethodSpec::direct("findLast", array_find_last),
    MethodSpec::direct("findLastIndex", array_find_last_index),
    MethodSpec::direct("forEach", array_for_each),
    MethodSpec::direct("map", array_map),
    MethodSpec::direct("filter", array_filter),
    MethodSpec::direct("every", array_every),
    MethodSpec::direct("some", array_some),
    MethodSpec::direct("reduce", array_reduce),
    MethodSpec::direct("reduceRight", array_reduce_right),
    MethodSpec::direct("flat", array_flat),
    MethodSpec::direct("flatMap", array_flat_map),
    MethodSpec::direct("concat", array_concat),
    MethodSpec::direct("slice", array_slice),
    MethodSpec::direct("join", array_join),
    MethodSpec::direct("toString", array_to_string),
    MethodSpec::direct("toLocaleString", array_to_locale_string),
    MethodSpec::direct("toReversed", ops::reversed),
    MethodSpec::direct("toSorted", ops::sorted),
    MethodSpec::direct("toSpliced", ops::spliced),
    MethodSpec::direct("with", ops::with_index),
    MethodSpec::direct("keys", ops::keys),
    MethodSpec::direct("entries", ops::entries),
    MethodSpec::direct("values", ops::values),
];

#[inline(never)]
#[optimize(size)]
pub(super) fn install_extra(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    array_proto: ObjectId,
    object_proto: Option<ObjectId>,
    iterator_atom: Atom,
) {
    let proto = Value::from_object(array_proto);
    install_methods(vm, host, proto, ARRAY_PROTO_EXTRA_METHODS);
    let values_atom = vm.atoms.intern("values");
    let Ok(values_fn) = get_property(vm, host, proto, values_atom) else {
        return;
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
    let tag = crate::builtins::sval(vm, "Array Iterator");
    let _ = crate::builtins::object::define_data(
        vm,
        iterator_proto,
        tag_atom,
        tag,
        PropertyFlags::CONFIGURABLE,
    );
    crate::builtins::object::add_method(vm, iterator_proto_value, "next", ops::iter_next, 0);
    let proto_slot = Atom::ARRAY_ITER_PROTO;
    let _ = crate::builtins::object::define_data(
        vm,
        array_proto,
        proto_slot,
        iterator_proto_value,
        PropertyFlags::NONE,
    );
}

/// What a method that calls a function for each element works with. The length is the one at
/// the start, because elements that the function adds are not visited.
struct Elements<'a> {
    source: Value,
    len: u64,
    callback: &'a Callback,
}

impl Elements<'_> {
    #[inline]
    fn call(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        index: u64,
        value: Value,
    ) -> R<Value> {
        let args = [value, index_key(index), self.source];
        self.callback.call(vm, host, &args)
    }
}

#[inline]
fn with_elements(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    this_arg: Value,
    body: &mut dyn FnMut(&mut Vm, &mut dyn HostHooks<Vm>, Elements<'_>) -> R<Value>,
) -> R<Value> {
    let source = to_object(vm, host, this)?;
    let callback = arg(args, 0);
    with_roots(vm, |vm| {
        vm.root_temp(source);
        vm.root_temp(callback);
        vm.root_temp(this_arg);
        let len = length_of(vm, host, source)?;
        require_callable(vm, callback)?;
        let mut out = None;
        with_callback_dyn(vm, host, callback, this_arg, &mut |vm, host, callback| {
            let list = Elements {
                source,
                len,
                callback,
            };
            out = Some(body(vm, host, list)?);
            Ok(())
        })?;
        out.ok_or_else(|| err(ErrorKind::InternalError, "callback body did not run"))
    })
}

#[derive(Clone, Copy)]
enum Search {
    ForEach,
    Some,
    Every,
    Find,
    FindIndex,
    FindLast,
    FindLastIndex,
}

impl Search {
    fn runs_backwards(self) -> bool {
        matches!(self, Self::FindLast | Self::FindLastIndex)
    }

    fn by_index(self) -> bool {
        matches!(self, Self::FindIndex | Self::FindLastIndex)
    }
}

fn search_elements(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    kind: Search,
) -> R<Value> {
    let this_arg = arg(args, 1);
    with_elements(
        vm,
        host,
        this,
        args,
        this_arg,
        &mut |vm, host, list| match kind {
            Search::ForEach => {
                for index in 0..list.len {
                    if let Some(value) = present_at(vm, host, list.source, index)? {
                        list.call(vm, host, index, value)?;
                    }
                }
                Ok(Value::UNDEFINED)
            }
            Search::Some | Search::Every => {
                let wanted = matches!(kind, Search::Some);
                for index in 0..list.len {
                    let Some(value) = present_at(vm, host, list.source, index)? else {
                        continue;
                    };
                    let result = list.call(vm, host, index, value)?;
                    if to_bool(vm, result) == wanted {
                        return Ok(if wanted { TRUE } else { FALSE });
                    }
                }
                Ok(if wanted { FALSE } else { TRUE })
            }
            _ => {
                let reverse = kind.runs_backwards();
                for step in 0..list.len {
                    let index = if reverse { list.len - 1 - step } else { step };
                    let value = value_at(vm, host, list.source, index)?;
                    let roots = vm.heap.roots.len();
                    vm.root_temp(value);
                    let result = list.call(vm, host, index, value)?;
                    if to_bool(vm, result) {
                        return Ok(if kind.by_index() {
                            index_key(index)
                        } else {
                            value
                        });
                    }
                    vm.heap.roots.truncate(roots);
                }
                Ok(if kind.by_index() {
                    Value::from_i32(-1)
                } else {
                    Value::UNDEFINED
                })
            }
        },
    )
}

fn array_find(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    search_elements(vm, host, this, args, Search::Find)
}

fn array_find_index(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    search_elements(vm, host, this, args, Search::FindIndex)
}

fn array_find_last(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    search_elements(vm, host, this, args, Search::FindLast)
}

fn array_find_last_index(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    search_elements(vm, host, this, args, Search::FindLastIndex)
}

fn array_for_each(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    search_elements(vm, host, this, args, Search::ForEach)
}

// Callbacks can nest hundreds of levels deep, and each level keeps the frame of its method. The
// helpers below are not inlined, so that what they need does not stay on the stack.

/// Creates the result object when the array has a species constructor of its own.
#[optimize(size)]
#[inline(never)]
fn species_target(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    len: u64,
) -> R<Option<Value>> {
    species_create(vm, host, source, len)
}

#[optimize(size)]
#[inline(never)]
fn empty_results(len: u64) -> R<Vec<Value>> {
    let too_long = || err(ErrorKind::RangeError, "Invalid array length");
    if len > MAX_ARRAY_MATERIALIZE_LEN {
        return Err(too_long());
    }
    let mut results = Vec::new();
    results
        .try_reserve_exact(len as usize)
        .map_err(|_| too_long())?;
    results.resize(len as usize, Value::EMPTY);
    Ok(results)
}

#[inline(never)]
fn finish_results(vm: &mut Vm, target: Option<Value>, results: Vec<Value>) -> R<Value> {
    match target {
        Some(result) => Ok(result),
        None => make_array_owned(vm, results),
    }
}

/// Makes the array of the values that `filter` kept as the roots from `start` on.
#[inline(never)]
fn rooted_results(vm: &mut Vm, start: usize) -> R<Value> {
    let kind = crate::builtins::array_ops::kind_from_values(&vm.heap.roots.values()[start..]);
    Ok(crate::vm::new_array(vm, kind))
}

fn map_elements(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, list: Elements<'_>) -> R<Value> {
    let target = species_target(vm, host, list.source, list.len)?;
    let mut results = match target {
        Some(_) => Vec::new(),
        None => empty_results(list.len)?,
    };
    for index in 0..list.len {
        let Some(value) = present_at(vm, host, list.source, index)? else {
            continue;
        };
        let mapped = list.call(vm, host, index, value)?;
        vm.root_temp(mapped);
        match target {
            Some(result) => create_data_property_or_throw(vm, host, result, index, mapped)?,
            None => results[index as usize] = mapped,
        }
    }
    finish_results(vm, target, results)
}

fn filter_elements(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, list: Elements<'_>) -> R<Value> {
    let target = species_target(vm, host, list.source, 0)?;
    let start = vm.heap.roots.len();
    let mut count = 0;
    for index in 0..list.len {
        let Some(value) = present_at(vm, host, list.source, index)? else {
            continue;
        };
        vm.heap.roots.truncate(start + count);
        vm.root_temp(value);
        let keep = list.call(vm, host, index, value)?;
        if !to_bool(vm, keep) {
            continue;
        }
        if let Some(result) = target {
            create_data_property_or_throw(vm, host, result, count as u64, value)?;
        }
        count += 1;
    }
    vm.heap.roots.truncate(start + count);
    match target {
        Some(result) => Ok(result),
        None => rooted_results(vm, start),
    }
}

#[optimize(size)]
fn flat_map_elements(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, list: Elements<'_>) -> R<Value> {
    let target = species_target(vm, host, list.source, 0)?;
    let mut out: Vec<Value> = Vec::new();
    for index in 0..list.len {
        let Some(value) = present_at(vm, host, list.source, index)? else {
            continue;
        };
        let mapped = list.call(vm, host, index, value)?;
        vm.root_temp(mapped);
        if is_array_value(vm, host, mapped)? {
            let mapped_len = length_of(vm, host, mapped)?;
            flatten_into(vm, host, mapped, mapped_len, 0, &mut out)?;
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
}

#[derive(Clone, Copy)]
enum Build {
    Map,
    Filter,
    FlatMap,
}

fn build_elements(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    kind: Build,
) -> R<Value> {
    let this_arg = arg(args, 1);
    with_elements(
        vm,
        host,
        this,
        args,
        this_arg,
        &mut |vm, host, list| match kind {
            Build::Map => map_elements(vm, host, list),
            Build::Filter => filter_elements(vm, host, list),
            Build::FlatMap => flat_map_elements(vm, host, list),
        },
    )
}

fn array_map(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    build_elements(vm, host, this, args, Build::Map)
}

fn array_filter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    build_elements(vm, host, this, args, Build::Filter)
}

fn array_every(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    search_elements(vm, host, this, args, Search::Every)
}

fn array_some(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    search_elements(vm, host, this, args, Search::Some)
}

fn reduce_initial(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    len: u64,
    reverse: bool,
) -> R<(Value, u64)> {
    if args.len() > 1 {
        return Ok((args[1], if reverse { len } else { 0 }));
    }
    let mut cursor = if reverse { len } else { 0 };
    let end = if reverse { 0 } else { len };
    while cursor != end {
        let index = if reverse { cursor - 1 } else { cursor };
        let next = if reverse { index } else { index + 1 };
        if let Some(value) = present_at(vm, host, this, index)? {
            return Ok((value, next));
        }
        cursor = next;
    }
    Err(err(
        ErrorKind::TypeError,
        "Reduce of empty array with no initial value",
    ))
}

fn reduce_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    reverse: bool,
) -> R<Value> {
    let this_arg = Value::UNDEFINED;
    with_elements(vm, host, this, args, this_arg, &mut |vm, host, list| {
        let (mut acc, start) = reduce_initial(vm, host, list.source, args, list.len, reverse)?;
        let roots = vm.heap.roots.len();
        let end = if reverse { 0 } else { list.len };
        let mut cursor = start;
        while cursor != end {
            let index = if reverse { cursor - 1 } else { cursor };
            cursor = if reverse { index } else { index + 1 };
            vm.heap.roots.truncate(roots);
            vm.root_temp(acc);
            if let Some(value) = present_at(vm, host, list.source, index)? {
                let args = [acc, value, index_key(index), list.source];
                acc = list.callback.call(vm, host, &args)?;
            }
        }
        Ok(acc)
    })
}

fn array_reduce(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    reduce_impl(vm, host, this, args, false)
}

fn array_reduce_right(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    reduce_impl(vm, host, this, args, true)
}

#[optimize(size)]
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

/// Appends the elements of a plain hole-free dense array of exactly `len` elements and charges
/// the element accesses the generic path would. Returns false for anything else.
#[optimize(size)]
fn extend_dense(vm: &mut Vm, value: Value, len: u64, out: &mut Vec<Value>) -> R<bool> {
    let Some(kind) = dense_concat_kind(vm, value, len) else {
        return Ok(false);
    };
    let first = out.len();
    match kind {
        ElementsKind::PackedValues(data) => out.extend_from_slice(data),
        ElementsKind::PackedI32(data) => {
            out.extend(data.iter().map(|&value| Value::from_i32(value)));
        }
        ElementsKind::PackedF64(data) => {
            out.extend(data.iter().map(|&value| Value::from_f64(value)));
        }
        ElementsKind::InlineI32 { len: count, data } => {
            let items = ElementsKind::inline_i32_slice(*count, data);
            out.extend(items.iter().map(|&value| Value::from_i32(value)));
        }
        ElementsKind::InlineValue(value) if !value.is_empty() => out.push(*value),
        _ => return Ok(false),
    }
    // A later callback or getter can collect, so the appended values have to be rooted.
    for &value in out[first..].iter().filter(|value| value.is_gc_managed()) {
        vm.root_temp(value);
    }
    vm.charge_work(len * 2 * ELEMENT_ACCESS_WORK)?;
    Ok(true)
}

#[optimize(size)]
fn flatten_into(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    len: u64,
    depth: u32,
    out: &mut Vec<Value>,
) -> R<()> {
    if depth == 0 {
        if extend_dense(vm, source, len, out)? {
            return Ok(());
        }
        for index in 0..len {
            if let Some(value) = present_at(vm, host, source, index)? {
                vm.root_temp(value);
                out.push(value);
            }
        }
        return Ok(());
    }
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
        let Some(value) = present_at(vm, host, current, index)? else {
            continue;
        };
        vm.root_temp(value);
        if remaining > 0 && is_array_value(vm, host, value)? {
            let nested_len = length_of(vm, host, value)?;
            if remaining == 1 && extend_dense(vm, value, nested_len, out)? {
                continue;
            }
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

#[optimize(size)]
fn array_flat(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let len = length_of(vm, host, this)?;
        let depth = flat_depth(vm, host, arg(args, 0))?;
        let target = species_target(vm, host, this, 0)?;
        let mut out: Vec<Value> = Vec::with_capacity(len.min(4096) as usize);
        flatten_into(vm, host, this, len, depth, &mut out)?;
        match target {
            Some(result) => {
                define_values(vm, host, result, &out, 0)?;
                Ok(result)
            }
            None => make_array_owned(vm, out),
        }
    })
}

#[optimize(size)]
fn array_flat_map(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    build_elements(vm, host, this, args, Build::FlatMap)
}

fn array_slice(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    if let Some(result) = super::concat::slice_plain(vm, this, args) {
        return result;
    }
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let len = length_of(vm, host, this)?;
        let start = normalize_index_u64(vm, host, arg(args, 0), len, 0)?;
        let end = normalize_index_u64(vm, host, arg(args, 1), len, len)?;
        let count = end.saturating_sub(start);
        let target = species_target(vm, host, this, count)?;
        if let Some(result) = target {
            vm.root_temp(result);
            for index in start..end {
                let Some(element) = present_at(vm, host, this, index)? else {
                    continue;
                };
                vm.root_temp(element);
                create_data_property_or_throw(vm, host, result, index - start, element)?;
            }
            set_property(
                vm,
                host,
                result,
                Atom::LENGTH,
                Value::from_number(count as f64),
                true,
            )?;
            return Ok(result);
        }
        if count > u64::from(u32::MAX) {
            return Err(err(ErrorKind::RangeError, "Invalid array length"));
        }
        ops::slice_to_array(vm, host, this, start, end, len)
    })
}

fn array_join(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let separator = arg(args, 0);
    let fast = super::join::join_plain(vm, this, separator);
    if !fast.is_empty() {
        return Ok(fast);
    }
    let this = to_object(vm, host, this)?;
    ops::join_to_value(vm, host, this, separator)
}

#[optimize(size)]
fn is_concat_spreadable(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, item: Value) -> R<bool> {
    if !item.is_object() {
        return Ok(false);
    }
    let atom = Atom::from_symbol(SYMBOL_CONCAT_SPREADABLE);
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
    value: Option<Value>,
) -> R<()> {
    match (target, value) {
        (Some(result), Some(value)) => {
            vm.root_temp(value);
            create_data_property_or_throw(vm, host, result, *next, value)?;
        }
        (None, Some(value)) => {
            // A later getter can collect before make_array_owned roots the list.
            vm.root_temp(value);
            values.push(value);
        }
        (None, None) => values.push(Value::EMPTY),
        _ => {}
    }
    *next = next
        .checked_add(1)
        .ok_or_else(|| err(ErrorKind::TypeError, "Invalid array length"))?;
    Ok(())
}

#[optimize(size)]
fn concat_item_into(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    item: Value,
    target: Option<Value>,
    values: &mut Vec<Value>,
    next: &mut u64,
    more: bool,
) -> R<()> {
    if !is_concat_spreadable(vm, host, item)? {
        return concat_store(vm, host, target, values, next, Some(item));
    }
    let len = length_of(vm, host, item)?;
    if u128::from(*next) + u128::from(len) > u128::from(MAX_SAFE_LENGTH_U64) {
        return Err(err(ErrorKind::TypeError, "Invalid array length"));
    }
    if target.is_none()
        && let Some(kind) = dense_concat_kind(vm, item, len)
    {
        let first = values.len();
        let holds_values = matches!(
            kind,
            ElementsKind::PackedValues(_) | ElementsKind::InlineValue(_)
        );
        match kind {
            ElementsKind::PackedValues(data) => values.extend_from_slice(data),
            ElementsKind::InlineI32 { len, data } => {
                let items = ElementsKind::inline_i32_slice(*len, data);
                values.extend(items.iter().map(|&value| Value::from_i32(value)));
            }
            ElementsKind::InlineValue(value) => values.push(*value),
            ElementsKind::PackedI32(data) => {
                values.extend(data.iter().map(|&value| Value::from_i32(value)));
            }
            ElementsKind::PackedF64(data) => {
                values.extend(data.iter().map(|&value| Value::from_f64(value)));
            }
            _ => {}
        }
        if more && holds_values {
            // A getter of a later argument can empty this array and collect.
            for &value in values[first..].iter().filter(|value| value.is_gc_managed()) {
                vm.root_temp(value);
            }
        }
        *next = next
            .checked_add(len)
            .ok_or_else(|| err(ErrorKind::TypeError, "Invalid array length"))?;
        return Ok(());
    }
    for index in 0..len {
        let value = present_at(vm, host, item, index)?;
        concat_store(vm, host, target, values, next, value)?;
    }
    Ok(())
}

#[optimize(size)]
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
    if let Some(result) = super::concat::concat_plain(vm, this, args) {
        return result;
    }
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        root_args(vm, args);
        let target = species_target(vm, host, this, 0)?;
        let mut values: Vec<Value> = Vec::new();
        let mut next = 0u64;
        concat_item_into(
            vm,
            host,
            this,
            target,
            &mut values,
            &mut next,
            !args.is_empty(),
        )?;
        for (index, &item) in args.iter().enumerate() {
            let more = index + 1 < args.len();
            concat_item_into(vm, host, item, target, &mut values, &mut next, more)?;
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
