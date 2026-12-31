// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Extended ES2025 `Array.prototype` methods, iterators, and change-by-copy APIs.

use alloc::vec::Vec;

use smallvec::SmallVec;

use super::format::{array_to_locale_string, array_to_string};
use super::ops;
use super::*;
use crate::platform::math;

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

pub(crate) const SEARCH_FOR_EACH: u16 = 0;
pub(crate) const SEARCH_SOME: u16 = 1;
pub(crate) const SEARCH_EVERY: u16 = 2;
pub(crate) const SEARCH_FIND: u16 = 3;
pub(crate) const SEARCH_FIND_INDEX: u16 = 4;
pub(crate) const SEARCH_FIND_LAST: u16 = 5;
pub(crate) const SEARCH_FIND_LAST_INDEX: u16 = 6;

fn search_elements(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    kind: u16,
) -> R<Value> {
    let this_arg = arg(args, 1);
    with_elements(vm, host, this, args, this_arg, &mut |vm, host, list| {
        search_prepared(vm, host, list, kind)
    })
}

/// Shares the search callback loop with prepared proxy rounds without rechecking arguments.
/// Keeps the generic builtin path and the proxy fallback on one implementation.
fn search_prepared(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    list: Elements<'_>,
    kind: u16,
) -> R<Value> {
    match kind {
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
    }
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
    map_elements_prepared(vm, host, list, None)
}

/// Runs the map loop with an already-resolved species target when a proxy round provides one.
/// Avoids re-running the observable constructor and species lookups on fallback calls.
fn map_elements_prepared(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    list: Elements<'_>,
    prepared_target: Option<Option<Value>>,
) -> R<Value> {
    let target = match prepared_target {
        Some(target) => target,
        None => species_target(vm, host, list.source, list.len)?,
    };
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
    filter_elements_prepared(vm, host, list, None)
}

/// Runs the filter loop with an already-resolved species target when a proxy round provides one.
/// Avoids re-running the observable constructor and species lookups on fallback calls.
fn filter_elements_prepared(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    list: Elements<'_>,
    prepared_target: Option<Option<Value>>,
) -> R<Value> {
    let target = match prepared_target {
        Some(target) => target,
        None => species_target(vm, host, list.source, 0)?,
    };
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

enum RootedStorage {
    Local(Vec<Value>),
    Heap { array: Value, elements: ElementsId },
}

/// Holds non-GC values locally and spills to a rooted plain array on the first GC value
/// so large collections avoid both root-stack growth and temporary array allocations.
struct RootedList {
    root_slot: usize,
    storage: RootedStorage,
}

impl RootedList {
    fn new(vm: &mut Vm, cap: usize) -> Self {
        let root_slot = vm.heap.roots.len();
        vm.root_temp(Value::UNDEFINED);
        Self {
            root_slot,
            storage: RootedStorage::Local(Vec::with_capacity(cap)),
        }
    }

    #[cold]
    #[inline(never)]
    fn spill_to_heap(&mut self, vm: &mut Vm, keep: Value) -> R<ElementsId> {
        let taken = match &mut self.storage {
            RootedStorage::Local(values) => core::mem::take(values),
            RootedStorage::Heap { elements, .. } => return Ok(*elements),
        };
        let base = vm.enter_roots();
        vm.root_temp(keep);
        let array = crate::vm::new_array(vm, ElementsKind::PackedValues(taken));
        vm.heap.roots.set(self.root_slot, array);
        vm.exit_roots(base);
        let elements = array
            .as_object()
            .and_then(|id| vm.heap.elements_of(id))
            .ok_or_else(|| err(ErrorKind::InternalError, "rooted list has no elements"))?;
        self.storage = RootedStorage::Heap { array, elements };
        Ok(elements)
    }

    #[cold]
    #[inline(never)]
    fn spill_and_push(&mut self, vm: &mut Vm, value: Value) -> R<()> {
        let base = vm.enter_roots();
        vm.root_temp(value);
        let result = self
            .spill_to_heap(vm, value)
            .and_then(|elements| push_heap_elements(vm, elements, value));
        vm.exit_roots(base);
        result
    }

    #[inline]
    fn push(&mut self, vm: &mut Vm, value: Value) -> R<()> {
        match &mut self.storage {
            RootedStorage::Local(values) if !value.is_gc_managed() => {
                values.push(value);
                Ok(())
            }
            RootedStorage::Local(_) => self.spill_and_push(vm, value),
            RootedStorage::Heap { elements, .. } => push_heap_elements(vm, *elements, value),
        }
    }

    fn define_on(&self, vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value) -> R<()> {
        match &self.storage {
            RootedStorage::Local(values) => {
                for (index, &value) in values.iter().enumerate() {
                    if !value.is_empty() {
                        create_data_property_or_throw(vm, host, target, index as u64, value)?;
                    }
                }
                Ok(())
            }
            RootedStorage::Heap { elements, .. } => define_heap_on(vm, host, target, *elements),
        }
    }

    fn extend_dense(&mut self, vm: &mut Vm, value: Value, len: u64) -> R<bool> {
        let Some((source, has_gc)) = dense_concat_info(vm, value, len) else {
            return Ok(false);
        };
        if let RootedStorage::Local(data) = &mut self.storage
            && !has_gc
        {
            return Ok(match source {
                DenseConcatSource::Arena(src_id) => vm
                    .heap
                    .elements
                    .get(src_id)
                    .is_some_and(|kind| append_dense_kind(kind, data)),
                DenseConcatSource::Inline { len, values, .. } => {
                    data.extend_from_slice(&values[..usize::from(len)]);
                    true
                }
            });
        }
        self.extend_dense_heap(vm, value, source)
    }

    #[cold]
    #[inline(never)]
    fn extend_dense_heap(
        &mut self,
        vm: &mut Vm,
        value: Value,
        source: DenseConcatSource,
    ) -> R<bool> {
        let dst_id = match self.storage {
            RootedStorage::Local(_) => self.spill_to_heap(vm, value)?,
            RootedStorage::Heap { elements, .. } => elements,
        };
        let mut taken = take_heap_elements(vm, dst_id)?;
        let result = match source {
            DenseConcatSource::Arena(src_id) => vm
                .heap
                .elements
                .get(src_id)
                .is_some_and(|kind| append_dense_kind(kind, &mut taken)),
            DenseConcatSource::Inline { id, len, .. } => {
                let mut buf = [Value::EMPTY; 4];
                let items = vm.heap.copy_inline_elements(id, u32::from(len), &mut buf);
                taken.extend_from_slice(items);
                true
            }
        };
        put_heap_elements(vm, dst_id, taken)?;
        Ok(result)
    }

    fn into_array(self, vm: &mut Vm) -> R<Value> {
        match self.storage {
            RootedStorage::Local(values) => {
                let kind = crate::builtins::elements_from_owned(values);
                Ok(crate::vm::new_array(vm, kind))
            }
            RootedStorage::Heap { array, .. } => Ok(array),
        }
    }
}

fn push_heap_elements(vm: &mut Vm, elements: ElementsId, value: Value) -> R<()> {
    let Some(mut kind) = vm.heap.elements.get_mut(elements) else {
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
    data.push(value);
    Ok(())
}

fn take_heap_elements(vm: &mut Vm, elements: ElementsId) -> R<Vec<Value>> {
    let Some(mut kind) = vm.heap.elements.get_mut(elements) else {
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
    Ok(core::mem::take(data))
}

fn put_heap_elements(vm: &mut Vm, elements: ElementsId, values: Vec<Value>) -> R<()> {
    let Some(mut kind) = vm.heap.elements.get_mut(elements) else {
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
    *data = values;
    Ok(())
}

fn define_heap_on(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    elements: ElementsId,
) -> R<()> {
    let len = match vm.heap.elements.get(elements) {
        Some(ElementsKind::PackedValues(data)) => data.len(),
        _ => 0,
    };
    for index in 0..len {
        let value = match vm.heap.elements.get(elements) {
            Some(ElementsKind::PackedValues(data)) => data.get(index).copied(),
            _ => None,
        };
        let Some(value) = value else {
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

#[optimize(size)]
fn flat_map_elements(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, list: Elements<'_>) -> R<Value> {
    let target = species_target(vm, host, list.source, 0)?;
    let mut out = RootedList::new(vm, 0);
    for index in 0..list.len {
        let iter_roots = vm.heap.roots.len();
        let Some(value) = present_at(vm, host, list.source, index)? else {
            continue;
        };
        let mapped = list.call(vm, host, index, value)?;
        vm.root_temp(mapped);
        if is_array_value(vm, host, mapped)? {
            let mapped_len = length_of(vm, host, mapped)?;
            if mapped_len > 0 {
                flatten_into(vm, host, mapped, mapped_len, 0, &mut out)?;
            }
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
        None => out.into_array(vm),
    }
}

pub(crate) const BUILD_MAP: u16 = 7;
pub(crate) const BUILD_FILTER: u16 = 8;
pub(crate) const BUILD_FLAT_MAP: u16 = 9;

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

/// Runs the prepared callback loop for a proxy array method without rechecking `length`,
/// callability, or species so observable traps are never invoked twice.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(crate) fn run_callback_prepared(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    magic: u16,
    source: Value,
    len: u64,
    callback: Value,
    this_arg: Value,
    reduce_init: Option<Value>,
    prepared_target: Option<Option<Value>>,
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(source);
        vm.root_temp(callback);
        vm.root_temp(this_arg);
        if let Some(init) = reduce_init {
            vm.root_temp(init);
        }
        let mut out = None;
        with_callback_dyn(vm, host, callback, this_arg, &mut |vm, host, callback| {
            let list = Elements {
                source,
                len,
                callback,
            };
            out = Some(match magic {
                SEARCH_FOR_EACH..=SEARCH_FIND_LAST_INDEX => search_prepared(vm, host, list, magic)?,
                BUILD_MAP..=BUILD_FLAT_MAP => match magic {
                    BUILD_MAP => map_elements_prepared(vm, host, list, prepared_target)?,
                    BUILD_FILTER => filter_elements_prepared(vm, host, list, prepared_target)?,
                    _ => flat_map_elements(vm, host, list)?,
                },
                _ => reduce_prepared(vm, host, list, magic == REDUCE_BACKWARD, reduce_init)?,
            });
            Ok(())
        })?;
        out.ok_or_else(|| err(ErrorKind::InternalError, "callback body did not run"))
    })
}

fn reduce_initial(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    len: u64,
    reverse: bool,
    initial: Option<Value>,
) -> R<(Value, u64)> {
    if let Some(value) = initial {
        return Ok((value, if reverse { len } else { 0 }));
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

/// Runs the reduce loop from a prepared initial value or the first present element.
/// Shares the generic and proxy fallback implementations without repeating argument checks.
fn reduce_prepared(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    list: Elements<'_>,
    reverse: bool,
    initial: Option<Value>,
) -> R<Value> {
    let (mut acc, start) = reduce_initial(vm, host, list.source, list.len, reverse, initial)?;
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
        let initial = if args.len() > 1 { Some(args[1]) } else { None };
        reduce_prepared(vm, host, list, reverse, initial)
    })
}

pub(crate) const REDUCE_FORWARD: u16 = 10;
pub(crate) const REDUCE_BACKWARD: u16 = 11;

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
    Ok(math::trunc(number).min(f64::from(u32::MAX)) as u32)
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
    let mut stack: SmallVec<[FlatFrame; 4]> = SmallVec::new();
    stack.push(FlatFrame {
        source,
        len,
        depth,
        next: 0,
    });
    while let Some(top) = stack.last_mut() {
        if top.next >= top.len {
            stack.pop();
            vm.heap
                .roots
                .truncate(stack_roots + stack.len().saturating_sub(1));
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
            if nested_len == 0 || (remaining == 1 && extend_dense(vm, value, nested_len, out)?) {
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

enum FlatOuter<'a> {
    Slice(&'a [Value]),
    Inline([Value; 4], usize),
}

impl FlatOuter<'_> {
    fn as_slice(&self) -> &[Value] {
        match self {
            Self::Slice(items) => items,
            Self::Inline(buf, len) => &buf[..*len],
        }
    }
}

struct FlatPlan {
    total: usize,
    work: u64,
    all_i32: bool,
    all_num: bool,
}

fn flat_outer_slice(vm: &Vm, id: ObjectId, len: u64) -> Option<FlatOuter<'_>> {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array || header.shape != ShapeId::DENSE_ARRAY {
        return None;
    }
    if header.elements.is_none() && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0 {
        let count = header.aux_u32;
        if u64::from(count) != len || count > 4 {
            return None;
        }
        let mut buf = [Value::EMPTY; 4];
        for (index, slot) in buf.iter_mut().take(count as usize).enumerate() {
            let val = vm.heap.inline_value(id, index as u8);
            if val.is_empty() {
                return None;
            }
            *slot = val;
        }
        return Some(FlatOuter::Inline(buf, count as usize));
    }
    let eid = header.elements?;
    match vm.heap.elements.get(eid)? {
        ElementsKind::PackedValues(items)
            if items.len() as u64 == len && !items.iter().any(|v| v.is_empty()) =>
        {
            Some(FlatOuter::Slice(items))
        }
        ElementsKind::InlineValue(val) if len == 1 && !val.is_empty() => {
            Some(FlatOuter::Slice(core::slice::from_ref(val)))
        }
        _ => None,
    }
}

fn scan_flat_inner_array(vm: &Vm, sub_id: ObjectId, plan: &mut FlatPlan) -> bool {
    let header = vm.heap.header(sub_id);
    if header.shape != ShapeId::DENSE_ARRAY {
        return false;
    }
    if header.elements.is_none() && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0 {
        let count = header.aux_u32 as usize;
        if count > 4 {
            return false;
        }
        for index in 0..count {
            let val = vm.heap.inline_value(sub_id, index as u8);
            if val.is_empty() {
                return false;
            }
            plan.all_i32 &= val.is_i32();
            plan.all_num &= val.is_number();
        }
        plan.total += count;
        plan.work += count as u64 * 2 * ELEMENT_ACCESS_WORK;
        return true;
    }
    let Some(eid) = header.elements else {
        return true;
    };
    let Some(kind) = vm.heap.elements.get(eid) else {
        return true;
    };
    match kind {
        ElementsKind::Empty => true,
        ElementsKind::InlineI32 { len, .. } => {
            let n = usize::from(*len);
            plan.total += n;
            plan.work += n as u64 * 2 * ELEMENT_ACCESS_WORK;
            true
        }
        ElementsKind::PackedI32(data) => {
            plan.total += data.len();
            plan.work += data.len() as u64 * 2 * ELEMENT_ACCESS_WORK;
            true
        }
        ElementsKind::PackedF64(data) => {
            plan.all_i32 = false;
            plan.total += data.len();
            plan.work += data.len() as u64 * 2 * ELEMENT_ACCESS_WORK;
            true
        }
        ElementsKind::InlineValue(val) => {
            if val.is_empty() {
                return false;
            }
            plan.all_i32 &= val.is_i32();
            plan.all_num &= val.is_number();
            plan.total += 1;
            plan.work += 2 * ELEMENT_ACCESS_WORK;
            true
        }
        ElementsKind::PackedValues(data) => {
            for &val in data {
                if val.is_empty() {
                    return false;
                }
                plan.all_i32 &= val.is_i32();
                plan.all_num &= val.is_number();
            }
            plan.total += data.len();
            plan.work += data.len() as u64 * 2 * ELEMENT_ACCESS_WORK;
            true
        }
        ElementsKind::Sparse(_) => false,
    }
}

fn scan_flat_depth1(vm: &Vm, items: &[Value]) -> Option<FlatPlan> {
    let mut plan = FlatPlan {
        total: 0,
        work: 0,
        all_i32: true,
        all_num: true,
    };
    for &item in items {
        plan.work += 2 * ELEMENT_ACCESS_WORK;
        if let Some(sub_id) = item.as_object() {
            let kind = vm.heap.kind_of(sub_id);
            if kind == ObjectKind::Proxy {
                return None;
            }
            if kind == ObjectKind::Array {
                if !scan_flat_inner_array(vm, sub_id, &mut plan) {
                    return None;
                }
                if plan.total > crate::builtins::MAX_DENSE_ARRAY_LEN as usize {
                    return None;
                }
                continue;
            }
        }
        plan.all_i32 &= item.is_i32();
        plan.all_num &= item.is_number();
        plan.total += 1;
        if plan.total > crate::builtins::MAX_DENSE_ARRAY_LEN as usize {
            return None;
        }
    }
    Some(plan)
}

fn fill_flat_i32(vm: &Vm, items: &[Value], out: &mut Vec<i32>) {
    for &item in items {
        let Some(sub_id) = item.as_object() else {
            out.push(item.as_i32().unwrap_or(0));
            continue;
        };
        let header = vm.heap.header(sub_id);
        if header.kind != ObjectKind::Array {
            out.push(item.as_i32().unwrap_or(0));
            continue;
        }
        if header.elements.is_none() && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0 {
            for index in 0..header.aux_u32 {
                out.push(
                    vm.heap
                        .inline_value(sub_id, index as u8)
                        .as_i32()
                        .unwrap_or(0),
                );
            }
            continue;
        }
        let Some(eid) = header.elements else {
            continue;
        };
        match vm.heap.elements.get(eid) {
            Some(ElementsKind::InlineI32 { len, data }) => {
                out.extend_from_slice(ElementsKind::inline_i32_slice(*len, data));
            }
            Some(ElementsKind::PackedI32(data)) => out.extend_from_slice(data),
            Some(ElementsKind::InlineValue(val)) => out.push(val.as_i32().unwrap_or(0)),
            Some(ElementsKind::PackedValues(data)) => {
                out.extend(data.iter().map(|v| v.as_i32().unwrap_or(0)));
            }
            _ => {}
        }
    }
}

fn fill_flat_f64(vm: &Vm, items: &[Value], out: &mut Vec<f64>) {
    for &item in items {
        let Some(sub_id) = item.as_object() else {
            out.push(item.as_f64().unwrap_or(0.0));
            continue;
        };
        let header = vm.heap.header(sub_id);
        if header.kind != ObjectKind::Array {
            out.push(item.as_f64().unwrap_or(0.0));
            continue;
        }
        if header.elements.is_none() && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0 {
            for index in 0..header.aux_u32 {
                out.push(
                    vm.heap
                        .inline_value(sub_id, index as u8)
                        .as_f64()
                        .unwrap_or(0.0),
                );
            }
            continue;
        }
        let Some(eid) = header.elements else {
            continue;
        };
        match vm.heap.elements.get(eid) {
            Some(ElementsKind::InlineI32 { len, data }) => {
                out.extend(
                    ElementsKind::inline_i32_slice(*len, data)
                        .iter()
                        .map(|&v| f64::from(v)),
                );
            }
            Some(ElementsKind::PackedI32(data)) => {
                out.extend(data.iter().map(|&v| f64::from(v)));
            }
            Some(ElementsKind::PackedF64(data)) => out.extend_from_slice(data),
            Some(ElementsKind::InlineValue(val)) => out.push(val.as_f64().unwrap_or(0.0)),
            Some(ElementsKind::PackedValues(data)) => {
                out.extend(data.iter().map(|v| v.as_f64().unwrap_or(0.0)));
            }
            _ => {}
        }
    }
}

fn fill_flat_values(vm: &Vm, items: &[Value], out: &mut Vec<Value>) {
    for &item in items {
        let Some(sub_id) = item.as_object() else {
            out.push(item);
            continue;
        };
        let header = vm.heap.header(sub_id);
        if header.kind != ObjectKind::Array {
            out.push(item);
            continue;
        }
        if header.elements.is_none() && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0 {
            for index in 0..header.aux_u32 {
                out.push(vm.heap.inline_value(sub_id, index as u8));
            }
            continue;
        }
        let Some(eid) = header.elements else {
            continue;
        };
        if let Some(kind) = vm.heap.elements.get(eid) {
            append_dense_kind(kind, out);
        }
    }
}

fn try_flat_depth1(vm: &mut Vm, this: Value, len: u64) -> R<Option<Value>> {
    if len == 0 {
        return Ok(Some(crate::vm::new_array(vm, ElementsKind::Empty)));
    }
    let Some(id) = this.as_object() else {
        return Ok(None);
    };
    let Some(plan) = flat_outer_slice(vm, id, len).and_then(|o| scan_flat_depth1(vm, o.as_slice()))
    else {
        return Ok(None);
    };
    vm.charge_work(plan.work)?;
    let kind = if plan.total == 0 {
        ElementsKind::Empty
    } else if plan.all_i32 {
        let mut out = Vec::with_capacity(plan.total);
        if let Some(outer) = flat_outer_slice(vm, id, len) {
            fill_flat_i32(vm, outer.as_slice(), &mut out);
        }
        match out.as_slice() {
            [a] => ElementsKind::InlineI32 {
                len: 1,
                data: [*a, 0, 0],
            },
            [a, b] => ElementsKind::InlineI32 {
                len: 2,
                data: [*a, *b, 0],
            },
            [a, b, c] => ElementsKind::InlineI32 {
                len: 3,
                data: [*a, *b, *c],
            },
            _ => ElementsKind::PackedI32(out),
        }
    } else if plan.all_num {
        let mut out = Vec::with_capacity(plan.total);
        if let Some(outer) = flat_outer_slice(vm, id, len) {
            fill_flat_f64(vm, outer.as_slice(), &mut out);
        }
        ElementsKind::PackedF64(out)
    } else {
        let mut out = Vec::with_capacity(plan.total);
        if let Some(outer) = flat_outer_slice(vm, id, len) {
            fill_flat_values(vm, outer.as_slice(), &mut out);
        }
        if out.len() == 1 {
            ElementsKind::InlineValue(out[0])
        } else {
            ElementsKind::PackedValues(out)
        }
    };
    Ok(Some(crate::vm::new_array(vm, kind)))
}

fn array_flat(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let len = length_of(vm, host, this)?;
        let depth = flat_depth(vm, host, arg(args, 0))?;
        let target = species_target(vm, host, this, 0)?;
        if depth == 1
            && target.is_none()
            && let Some(result) = try_flat_depth1(vm, this, len)?
        {
            return Ok(result);
        }
        let mut out = RootedList::new(vm, len.min(4096) as usize);
        flatten_into(vm, host, this, len, depth, &mut out)?;
        match target {
            Some(result) => {
                out.define_on(vm, host, result)?;
                Ok(result)
            }
            None => out.into_array(vm),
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
    if target.is_none() && values.extend_dense(vm, item, len)? {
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

#[derive(Clone, Copy)]
enum DenseConcatSource {
    Arena(ElementsId),
    Inline {
        id: ObjectId,
        len: u8,
        values: [Value; 4],
    },
}

/// Identifies a hole-free dense array matching `len` and whether any element is GC-managed,
/// so `RootedList` checks the source once and stays local for non-GC values.
fn dense_concat_info(vm: &Vm, item: Value, len: u64) -> Option<(DenseConcatSource, bool)> {
    let id = item.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array || header.shape != ShapeId::DENSE_ARRAY {
        return None;
    }
    if header.elements.is_none() && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0 {
        let count = header.aux_u32;
        if u64::from(count) != len || count == 0 || count > 4 {
            return None;
        }
        let mut gc = false;
        let mut values = [Value::EMPTY; 4];
        for (index, slot) in values.iter_mut().take(count as usize).enumerate() {
            let val = vm.heap.inline_value(id, index as u8);
            if val.is_empty() {
                return None;
            }
            gc |= val.is_gc_managed();
            *slot = val;
        }
        return Some((
            DenseConcatSource::Inline {
                id,
                len: count as u8,
                values,
            },
            gc,
        ));
    }
    let elements = header.elements?;
    let kind = vm.heap.elements.get(elements)?;
    if u64::from(kind.len()) != len {
        return None;
    }
    let has_gc = match kind {
        ElementsKind::PackedValues(data) => {
            let mut gc = false;
            for &val in data {
                if val.is_empty() {
                    return None;
                }
                gc |= val.is_gc_managed();
            }
            gc
        }
        ElementsKind::InlineValue(val) => {
            if val.is_empty() {
                return None;
            }
            val.is_gc_managed()
        }
        ElementsKind::Sparse(_) | ElementsKind::Empty => return None,
        ElementsKind::PackedI32(_)
        | ElementsKind::PackedF64(_)
        | ElementsKind::InlineI32 { .. } => false,
    };
    Some((DenseConcatSource::Arena(elements), has_gc))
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
        let mut values = RootedList::new(vm, 0);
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
            None => values.into_array(vm),
        }
    })
}

#[cfg(test)]
mod tests;
