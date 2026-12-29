// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Extended ES2025 `Array.prototype` methods, iterators, and change-by-copy APIs.

use super::format::{array_to_locale_string, array_to_string};
use super::ops;
use super::*;

const ARRAY_PROTO_EXTRA_METHODS: &[MethodSpec] = &[
    MethodSpec::named("toSorted", ops::sorted, 1),
    MethodSpec::direct("at", ops::at),
    MethodSpec::direct("indexOf", ops::index_of),
    MethodSpec::direct("lastIndexOf", ops::rindex),
    MethodSpec::direct("includes", ops::includes),
    MethodSpec::magic_named("find", callback_method, SEARCH_FIND, 1),
    MethodSpec::magic_named("findIndex", callback_method, SEARCH_FIND_INDEX, 1),
    MethodSpec::magic_named("findLast", callback_method, SEARCH_FIND_LAST, 1),
    MethodSpec::magic_named("findLastIndex", callback_method, SEARCH_FIND_LAST_INDEX, 1),
    MethodSpec::magic_named("forEach", callback_method, SEARCH_FOR_EACH, 1),
    MethodSpec::magic_named("map", callback_method, BUILD_MAP, 1),
    MethodSpec::magic_named("filter", callback_method, BUILD_FILTER, 1),
    MethodSpec::magic_named("every", callback_method, SEARCH_EVERY, 1),
    MethodSpec::magic_named("some", callback_method, SEARCH_SOME, 1),
    MethodSpec::magic_named("reduce", callback_method, REDUCE_FORWARD, 1),
    MethodSpec::magic_named("reduceRight", callback_method, REDUCE_BACKWARD, 1),
    MethodSpec::named("flat", array_flat, 0),
    MethodSpec::magic_named("flatMap", callback_method, BUILD_FLAT_MAP, 1),
    MethodSpec::direct("concat", array_concat),
    MethodSpec::direct("slice", array_slice),
    MethodSpec::direct("join", array_join),
    MethodSpec::direct("toString", array_to_string),
    MethodSpec::direct("toLocaleString", array_to_locale_string),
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

type ElementsBody<'a> = dyn FnMut(&mut Vm, &mut dyn HostHooks<Vm>, Elements<'_>) -> R<Value> + 'a;

#[inline]
fn with_elements(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    this_arg: Value,
    body: &mut ElementsBody<'_>,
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

const SEARCH_FOR_EACH: u16 = 0;
const SEARCH_SOME: u16 = 1;
const SEARCH_EVERY: u16 = 2;
const SEARCH_FIND: u16 = 3;
const SEARCH_FIND_INDEX: u16 = 4;
const SEARCH_FIND_LAST: u16 = 5;
const SEARCH_FIND_LAST_INDEX: u16 = 6;

fn search_elements(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    kind: u16,
) -> R<Value> {
    let this_arg = arg(args, 1);
    with_elements(
        vm,
        host,
        this,
        args,
        this_arg,
        &mut |vm, host, list| match kind {
            SEARCH_FOR_EACH => {
                for index in 0..list.len {
                    if let Some(value) = present_at(vm, host, list.source, index)? {
                        list.call(vm, host, index, value)?;
                    }
                }
                Ok(Value::UNDEFINED)
            }
            SEARCH_SOME | SEARCH_EVERY => {
                let wanted = kind == SEARCH_SOME;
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
                let reverse = matches!(kind, SEARCH_FIND_LAST | SEARCH_FIND_LAST_INDEX);
                let by_index = matches!(kind, SEARCH_FIND_INDEX | SEARCH_FIND_LAST_INDEX);
                for step in 0..list.len {
                    let index = if reverse { list.len - 1 - step } else { step };
                    let value = value_at(vm, host, list.source, index)?;
                    let roots = vm.heap.roots.len();
                    vm.root_temp(value);
                    let result = list.call(vm, host, index, value)?;
                    if to_bool(vm, result) {
                        return Ok(if by_index { index_key(index) } else { value });
                    }
                    vm.heap.roots.truncate(roots);
                }
                Ok(if by_index {
                    Value::from_i32(-1)
                } else {
                    Value::UNDEFINED
                })
            }
        },
    )
}

fn callback_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    magic: u16,
) -> R<Value> {
    match magic {
        SEARCH_FOR_EACH..=SEARCH_FIND_LAST_INDEX => search_elements(vm, host, this, args, magic),
        BUILD_MAP..=BUILD_FLAT_MAP => build_elements(vm, host, this, args, magic),
        _ => reduce_impl(vm, host, this, args, magic == REDUCE_BACKWARD),
    }
}

// Callbacks can nest hundreds of levels deep, and each level keeps the frame of its method. The
// helpers below are not inlined, so that what they need does not stay on the stack.

/// Creates the result object when the array has a species constructor of its own.
#[inline(never)]
fn species_target(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    len: u64,
) -> R<Option<Value>> {
    species_create(vm, host, source, len)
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
    let mut results = Vec::new();
    for index in 0..list.len {
        let iter_roots = vm.heap.roots.len();
        let Some(value) = present_at(vm, host, list.source, index)? else {
            if target.is_none() {
                results.push(Value::EMPTY);
            }
            continue;
        };
        let mapped = list.call(vm, host, index, value)?;
        vm.root_temp(mapped);
        match target {
            Some(result) => {
                create_data_property_or_throw(vm, host, result, index, mapped)?;
                vm.heap.roots.truncate(iter_roots);
            }
            None => results.push(mapped),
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

/// A rooted plain array holding collected values while JS can run, instead of the root stack.
struct RootedList {
    _array: Value,
    elements: ElementsId,
}

impl RootedList {
    fn new(vm: &mut Vm, cap: usize) -> R<Self> {
        let kind = ElementsKind::PackedValues(Vec::with_capacity(cap));
        let array = crate::vm::new_array(vm, kind);
        vm.root_temp(array);
        let elements = array
            .as_object()
            .and_then(|id| vm.heap.elements_of(id))
            .ok_or_else(|| err(ErrorKind::InternalError, "rooted list has no elements"))?;
        Ok(Self {
            _array: array,
            elements,
        })
    }

    fn extend(&mut self, vm: &mut Vm, values: &[Value]) -> R<()> {
        let Some(mut kind) = vm.heap.elements.get_mut(self.elements) else {
            return Err(err(
                ErrorKind::InternalError,
                "rooted list lost its elements",
            ));
        };
        let ElementsKind::PackedValues(data) = &mut *kind else {
            return Err(err(
                ErrorKind::InternalError,
                "rooted list changed its elements",
            ));
        };
        data.extend_from_slice(values);
        Ok(())
    }

    fn push(&mut self, vm: &mut Vm, value: Value) -> R<()> {
        self.extend(vm, &[value])
    }

    fn len(&self, vm: &Vm) -> usize {
        match vm.heap.elements.get(self.elements) {
            Some(ElementsKind::PackedValues(data)) => data.len(),
            _ => 0,
        }
    }

    /// Reads one value, so the heap borrow ends before the caller runs page code.
    fn value_at(&self, vm: &Vm, index: usize) -> Option<Value> {
        match vm.heap.elements.get(self.elements) {
            Some(ElementsKind::PackedValues(data)) => data.get(index).copied(),
            _ => None,
        }
    }

    /// Defines the list's values on `target` one at a time, keeping them rooted in the list
    /// while page code runs.
    fn define_on(&self, vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value) -> R<()> {
        let len = self.len(vm);
        for index in 0..len {
            let Some(value) = self.value_at(vm, index) else {
                return Err(err(
                    ErrorKind::InternalError,
                    "rooted list lost its elements",
                ));
            };
            if value.is_empty() {
                continue;
            }
            create_data_property_or_throw(vm, host, target, index as u64, value)?;
        }
        Ok(())
    }

    fn extend_dense(&mut self, vm: &mut Vm, value: Value, len: u64) -> R<bool> {
        if dense_concat_kind(vm, value, len).is_none() {
            return Ok(false);
        }
        // Safe to take the buffer out: nothing before it is put back allocates on the Wind heap,
        // so no collection can see the list empty, and each guard re-totals heap.elements bytes.
        let Some(mut kind) = vm.heap.elements.get_mut(self.elements) else {
            return Err(err(
                ErrorKind::InternalError,
                "rooted list lost its elements",
            ));
        };
        let ElementsKind::PackedValues(data) = &mut *kind else {
            return Err(err(
                ErrorKind::InternalError,
                "rooted list changed its elements",
            ));
        };
        let mut taken = core::mem::take(data);
        drop(kind);
        let result = match dense_concat_kind(vm, value, len) {
            Some(kind) => append_dense_kind(kind, &mut taken),
            None => false,
        };
        let Some(mut kind) = vm.heap.elements.get_mut(self.elements) else {
            return Err(err(
                ErrorKind::InternalError,
                "rooted list lost its elements",
            ));
        };
        let ElementsKind::PackedValues(data) = &mut *kind else {
            return Err(err(
                ErrorKind::InternalError,
                "rooted list changed its elements",
            ));
        };
        *data = taken;
        Ok(result)
    }

    fn into_values(self, vm: &mut Vm) -> Vec<Value> {
        let Some(mut kind) = vm.heap.elements.get_mut(self.elements) else {
            return Vec::new();
        };
        match &mut *kind {
            ElementsKind::PackedValues(data) => core::mem::take(data),
            _ => Vec::new(),
        }
    }
}

#[optimize(size)]
fn flat_map_elements(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, list: Elements<'_>) -> R<Value> {
    let target = species_target(vm, host, list.source, 0)?;
    let mut out = RootedList::new(vm, 0)?;
    for index in 0..list.len {
        let iter_roots = vm.heap.roots.len();
        let Some(value) = present_at(vm, host, list.source, index)? else {
            continue;
        };
        let mapped = list.call(vm, host, index, value)?;
        vm.root_temp(mapped);
        if is_array_value(vm, host, mapped)? {
            let mapped_len = length_of(vm, host, mapped)?;
            flatten_into(vm, host, mapped, mapped_len, 0, &mut out)?;
        } else {
            out.push(vm, mapped)?;
        }
        vm.heap.roots.truncate(iter_roots);
    }
    match target {
        Some(result) => {
            out.define_on(vm, host, result)?;
            Ok(result)
        }
        None => {
            // make_array_owned roots every value before its first Wind heap allocation.
            let values = out.into_values(vm);
            make_array_owned(vm, values)
        }
    }
}

const BUILD_MAP: u16 = 7;
const BUILD_FILTER: u16 = 8;
const BUILD_FLAT_MAP: u16 = 9;

fn build_elements(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    kind: u16,
) -> R<Value> {
    let this_arg = arg(args, 1);
    with_elements(
        vm,
        host,
        this,
        args,
        this_arg,
        &mut |vm, host, list| match kind {
            BUILD_MAP => map_elements(vm, host, list),
            BUILD_FILTER => filter_elements(vm, host, list),
            _ => flat_map_elements(vm, host, list),
        },
    )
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

const REDUCE_FORWARD: u16 = 10;
const REDUCE_BACKWARD: u16 = 11;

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

const MAX_FLAT_STACK: usize = 10_000;

/// Appends the elements of a plain hole-free dense array of exactly `len` elements and charges
/// the element accesses the generic path would. Returns false for anything else.
fn extend_dense(vm: &mut Vm, value: Value, len: u64, out: &mut RootedList) -> R<bool> {
    if !out.extend_dense(vm, value, len)? {
        return Ok(false);
    }
    vm.charge_work(len * 2 * ELEMENT_ACCESS_WORK)?;
    Ok(true)
}

fn flatten_into(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    len: u64,
    depth: u32,
    out: &mut RootedList,
) -> R<()> {
    if depth == 0 {
        if extend_dense(vm, source, len, out)? {
            return Ok(());
        }
        for index in 0..len {
            if let Some(value) = present_at(vm, host, source, index)? {
                out.push(vm, value)?;
            }
        }
        return Ok(());
    }
    let stack_roots = vm.heap.roots.len();
    vm.root_temp(source);
    let mut stack = Vec::new();
    stack.push(FlatFrame {
        source,
        len,
        depth,
        next: 0,
    });
    while let Some(top) = stack.last_mut() {
        if top.next >= top.len {
            stack.pop();
            vm.heap.roots.truncate(stack_roots + stack.len());
            continue;
        }
        let index = top.next;
        top.next += 1;
        let current = top.source;
        let remaining = top.depth;
        let Some(value) = present_at(vm, host, current, index)? else {
            continue;
        };
        let roots = vm.heap.roots.len();
        vm.root_temp(value);
        if remaining > 0 && is_array_value(vm, host, value)? {
            let nested_len = length_of(vm, host, value)?;
            if remaining == 1 && extend_dense(vm, value, nested_len, out)? {
                vm.heap.roots.truncate(roots);
                continue;
            }
            if stack.len() >= MAX_FLAT_STACK {
                return Err(err(
                    ErrorKind::RangeError,
                    "Maximum call stack size exceeded",
                ));
            }
            stack.push(FlatFrame {
                source: value,
                len: nested_len,
                depth: remaining - 1,
                next: 0,
            });
        } else {
            out.push(vm, value)?;
            vm.heap.roots.truncate(roots);
        }
    }
    Ok(())
}

fn array_flat(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let len = length_of(vm, host, this)?;
        let depth = flat_depth(vm, host, arg(args, 0))?;
        let target = species_target(vm, host, this, 0)?;
        let mut out = RootedList::new(vm, len.min(4096) as usize)?;
        flatten_into(vm, host, this, len, depth, &mut out)?;
        match target {
            Some(result) => {
                out.define_on(vm, host, result)?;
                Ok(result)
            }
            None => {
                // make_array_owned roots every value before its first Wind heap allocation.
                let values = out.into_values(vm);
                make_array_owned(vm, values)
            }
        }
    })
}

#[inline]
pub(super) fn append_dense_kind(kind: &ElementsKind, out: &mut Vec<Value>) -> bool {
    match kind {
        ElementsKind::PackedValues(data) => out.extend_from_slice(data),
        ElementsKind::PackedI32(data) => {
            out.extend(data.iter().map(|&value| Value::from_i32(value)));
        }
        ElementsKind::PackedF64(data) => {
            out.extend(data.iter().map(|&value| Value::from_f64(value)));
        }
        ElementsKind::InlineI32 { len, data } => {
            let items = ElementsKind::inline_i32_slice(*len, data);
            out.extend(items.iter().map(|&value| Value::from_i32(value)));
        }
        ElementsKind::InlineValue(value) if !value.is_empty() => out.push(*value),
        _ => return false,
    }
    true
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
            write_length(vm, host, result, count)?;
            return Ok(result);
        }
        ops::slice_to_array(vm, host, this, start, end, len)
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
    values: &mut RootedList,
    next: &mut u64,
    value: Option<Value>,
) -> R<()> {
    match (target, value) {
        (Some(result), Some(value)) => {
            let roots = vm.heap.roots.len();
            vm.root_temp(value);
            create_data_property_or_throw(vm, host, result, *next, value)?;
            vm.heap.roots.truncate(roots);
        }
        (None, Some(value)) => values.push(vm, value)?,
        (None, None) => values.push(vm, Value::EMPTY)?,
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
    values: &mut RootedList,
    next: &mut u64,
) -> R<()> {
    if !is_concat_spreadable(vm, host, item)? {
        return concat_store(vm, host, target, values, next, Some(item));
    }
    let len = length_of(vm, host, item)?;
    if u128::from(*next) + u128::from(len) > u128::from(MAX_SAFE_LENGTH_U64) {
        return Err(err(ErrorKind::TypeError, "Invalid array length"));
    }
    // V8 skips iterating spreadable items whose length exceeds u32::MAX without advancing
    // `next`, after the 2^53 - 1 overflow check, so match that instead of looping to OOM.
    if len > u64::from(u32::MAX) {
        return Ok(());
    }
    if target.is_none()
        && dense_concat_kind(vm, item, len).is_some()
        && values.extend_dense(vm, item, len)?
    {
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
        let mut values = RootedList::new(vm, 0)?;
        let mut next = 0u64;
        concat_item_into(vm, host, this, target, &mut values, &mut next)?;
        for &item in args.iter() {
            concat_item_into(vm, host, item, target, &mut values, &mut next)?;
        }
        match target {
            Some(result) => {
                write_length(vm, host, result, next)?;
                Ok(result)
            }
            None => {
                let values = values.into_values(vm);
                make_array_owned(vm, values)
            }
        }
    })
}

#[cfg(test)]
mod tests;
