// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Prototype-intactness checks for built-in iteration fast paths.
//! Kept apart from stepping so the checks stay out of the hot loop code.

use super::*;

pub(in crate::vm::iter) const ARRAY_INTACT: u32 = 1;
pub(in crate::vm::iter) const MAP_INTACT: u32 = 2;
pub(crate) const ARRAY_SPECIES_INTACT: u32 = 4;
pub(crate) const ARRAY_CONCAT_INTACT: u32 = 8;
pub(in crate::vm::iter) const GENERATOR_INTACT: u32 = 16;
pub(in crate::vm::iter) const ASYNC_GENERATOR_INTACT: u32 = 32;
pub(in crate::vm::iter) const GENERATOR_RETURN_INTACT: u32 = 64;
pub(in crate::vm::iter) const SET_INTACT: u32 = 128;
pub(in crate::vm::iter) const STRING_INTACT: u32 = 256;
pub(in crate::vm::iter) const ARRAY_ITER_SELF_INTACT: u32 = 512;
pub(in crate::vm::iter) const MAP_ITER_SELF_INTACT: u32 = 1024;
pub(in crate::vm::iter) const SET_ITER_SELF_INTACT: u32 = 2048;
pub(in crate::vm::iter) const TYPED_ARRAY_INTACT: u32 = 4096;
pub(in crate::vm::iter) const ARRAY_METHODS_INTACT: u32 = 8192;
pub(in crate::vm::iter) const MAP_METHODS_INTACT: u32 = 16384;
pub(in crate::vm::iter) const SET_METHODS_INTACT: u32 = 32768;
pub(in crate::vm::iter) const REGEXP_ITER_SELF_INTACT: u32 = 65536;
pub(crate) const TYPED_ARRAY_SPECIES_INTACT: u32 = 1 << 17;

/// Cached epoch and bitmask for unchanged built-in iteration prototypes. Any write to a
/// watched prototype bumps the epoch and invalidates this entry.
pub(crate) type KnownIteration = Option<(u64, ObjectId, u32)>;

pub(in crate::vm::iter) fn plain_generator_next(vm: &mut Vm, id: ObjectId) -> Option<Value> {
    let header = vm.heap.header(id);
    plain_generator_next_header(vm, &header)
}

pub(super) fn plain_generator_next_header(vm: &mut Vm, header: &ObjHeader) -> Option<Value> {
    if header.kind != ObjectKind::Generator
        || header.shape != ShapeId::EMPTY
        || iteration_flags(vm) & GENERATOR_INTACT == 0
    {
        return None;
    }
    let gen_proto = vm.intrinsics.generator.proto?;
    let plain = match header.proto {
        Some(proto) if proto == gen_proto => true,
        Some(proto) => {
            let proto_header = vm.heap.header(proto);
            proto_header.kind == ObjectKind::Ordinary
                && proto_header.shape == ShapeId::EMPTY
                && proto_header.proto == Some(gen_proto)
        }
        None => false,
    };
    if !plain {
        return None;
    }
    Some(Value::from_object(vm.intrinsics.generator.next?))
}

/// Checks whether `header` belongs to a plain array with an intact iterator protocol,
/// letting callers check length from their already-loaded `ElementsKind`.
#[inline]
pub(in crate::vm::iter) fn is_plain_array_header(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
) -> bool {
    header.kind == ObjectKind::Array
        && header.proto == vm.intrinsics.array_proto
        && (header.shape == ShapeId::DENSE_ARRAY || own_entry(vm, id, iterator_atom()).is_none())
        && (is_intact(vm) || creates_iterators(vm))
}

/// Whether nothing has changed how `id` iterates: a page may replace the method that creates
/// the iterator, on the array or its prototype, or the `next` method of all array iterators.
pub(in crate::vm::iter) fn is_plain_array(vm: &mut Vm, id: ObjectId) -> bool {
    let header = vm.heap.header(id);
    if !is_plain_array_header(vm, id, header) {
        return false;
    }
    if header.shape == ShapeId::DICT {
        let len = property::current_array_length(vm, id, header, Atom::LENGTH);
        return len.as_f64().is_some_and(|len| len <= f64::from(i32::MAX));
    }
    header
        .elements
        .map_or(0, |elements| vm.heap.elements.len(elements))
        <= i32::MAX as u32
}

/// Whether leaving a loop over an array early calls nothing. Array iterators inherit no
/// `return` method unless a page adds one.
pub(super) fn has_no_return(vm: &mut Vm) -> bool {
    let start = vm.intrinsics.array_iterator.proto;
    is_intact(vm) || inherits_no_return(vm, start)
}

/// Whether built-in iteration prototypes are unchanged since the last check. Returns a
/// `u32` bitmask so the cold check stays in one Wasm register without a stack slot.
#[inline]
pub(super) fn iteration_flags(vm: &mut Vm) -> u32 {
    let epoch = vm.heap.shapes.global_proto_epoch();
    match vm.array_iteration {
        Some((seen, proto, flags)) if seen == epoch && Some(proto) == vm.intrinsics.array_proto => {
            flags
        }
        _ => check(vm),
    }
}

#[inline]
pub(crate) fn is_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & ARRAY_INTACT != 0
}

#[inline]
pub(crate) fn map_is_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & MAP_INTACT != 0
}

#[inline]
pub(crate) fn set_is_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & SET_INTACT != 0
}

#[inline]
pub(in crate::vm::iter) fn array_iter_self_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & ARRAY_ITER_SELF_INTACT != 0
}

#[inline]
pub(in crate::vm::iter) fn map_iter_self_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & MAP_ITER_SELF_INTACT != 0
}

#[inline]
pub(in crate::vm::iter) fn set_iter_self_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & SET_ITER_SELF_INTACT != 0
}

#[inline]
pub(crate) fn regexp_iter_self_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & REGEXP_ITER_SELF_INTACT != 0
}

/// Whether strings still iterate the built-in way, with no `return` to call on an early end.
#[inline]
pub(crate) fn string_is_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & STRING_INTACT != 0
}

#[inline]
pub(crate) fn array_species_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & ARRAY_SPECIES_INTACT != 0
}

#[inline]
pub(crate) fn array_concat_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & ARRAY_CONCAT_INTACT != 0
}

#[inline]
pub(in crate::vm::iter) fn typed_array_is_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & TYPED_ARRAY_INTACT != 0
}

#[inline]
pub(crate) fn typed_array_species_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & TYPED_ARRAY_SPECIES_INTACT != 0
}

#[inline(always)]
pub(in crate::vm::iter) fn generator_is_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & GENERATOR_INTACT != 0
}

fn check_typed_array_species(vm: &Vm) -> (bool, Option<ObjectId>) {
    let Some(first_ctor) = vm.intrinsics.typed_array_ctors[0] else {
        return (false, None);
    };
    let Some(ta_base) = vm.heap.proto_of(first_ctor) else {
        return (false, None);
    };
    let species = Atom::from_symbol(crate::builtins::symbol::SYMBOL_SPECIES);
    let Some(sp_entry) = own_entry(vm, ta_base, species) else {
        return (false, Some(ta_base));
    };
    if !sp_entry.flags.is_accessor()
        || !crate::builtins::array::is_default_species_getter(vm, sp_entry.value)
    {
        return (false, Some(ta_base));
    }
    for i in 0..12 {
        let (Some(proto), Some(ctor)) = (
            vm.intrinsics.typed_array_protos[i],
            vm.intrinsics.typed_array_ctors[i],
        ) else {
            return (false, Some(ta_base));
        };
        if !holds_method(vm, proto, Atom::CONSTRUCTOR, Some(ctor)) {
            return (false, Some(ta_base));
        }
        let header = vm.heap.header(ctor);
        let valid_ctor = header.kind == ObjectKind::NativeFn
            && header.flags & crate::heap::FLAG_CTOR != 0
            && header.flags & crate::builtins::FLAG_NON_CONSTRUCTIBLE == 0
            && header.proto == Some(ta_base)
            && own_entry(vm, ctor, species).is_none();
        if !valid_ctor {
            return (false, Some(ta_base));
        }
    }
    (true, Some(ta_base))
}

/// Whether `String.prototype[Symbol.iterator]` and the `next` of string iterators are still
/// the ones the realm installed, found through the globals that installation recorded.
fn creates_string_iterators(vm: &mut Vm, iter_proto: Option<ObjectId>) -> bool {
    let (Some(string_proto), Some(iter_proto)) = (vm.intrinsics.string_proto, iter_proto) else {
        return false;
    };
    let iter_fn =
        super::super::gen_impl::hidden_global(vm, "__ks_string_iter_fn").and_then(Value::as_object);
    let iter_next = super::super::gen_impl::hidden_global(vm, "__ks_string_iter_next")
        .and_then(Value::as_object);
    creates_iterators_with(vm, Some(string_proto), iter_fn, Some(iter_proto), iter_next)
}

fn watch_opt(vm: &mut Vm, id: Option<ObjectId>, own: bool) {
    if let Some(id) = id {
        ic::watch(vm, id, own.then_some(id));
    }
}

#[inline(never)]
#[rustfmt::skip]
fn check(vm: &mut Vm) -> u32 {
    let (Some(arrays), Some(array_iter)) = (
        vm.intrinsics.array_proto,
        vm.intrinsics.array_iterator.proto,
    ) else {
        return 0;
    };
    let mut flags = 0u32;
    if creates_iterators(vm) && inherits_no_return(vm, Some(array_iter)) {
        flags |= ARRAY_INTACT;
    }
    if flags & ARRAY_INTACT != 0 {
        if inherits_iterator_self(vm, array_iter) {
            flags |= ARRAY_ITER_SELF_INTACT;
        }
        if typed_arrays_intact(vm) {
            flags |= TYPED_ARRAY_INTACT;
        }
    }
    if flags & ARRAY_ITER_SELF_INTACT != 0 && holds_native(vm, arrays, Atom::KEYS, array::keys)
        && holds_method(vm, arrays, Atom::VALUES, vm.intrinsics.array_values)
        && holds_native(vm, arrays, Atom::ENTRIES, array::entries) {
        flags |= ARRAY_METHODS_INTACT;
    }
    let map_iter = vm.intrinsics.map_iterator.proto;
    if creates_map_iterators(vm) && inherits_no_return(vm, map_iter) {
        flags |= MAP_INTACT;
    }
    if flags & MAP_INTACT != 0 && map_iter.is_some_and(|it| inherits_iterator_self(vm, it)) {
        flags |= MAP_ITER_SELF_INTACT;
    }
    if flags & MAP_ITER_SELF_INTACT != 0 && let Some(mp) = vm.intrinsics.map_proto
        && holds_native(vm, mp, Atom::KEYS, collections::map_keys)
        && holds_native(vm, mp, Atom::VALUES, collections::map_values)
        && holds_method(vm, mp, Atom::ENTRIES, vm.intrinsics.map_entries) {
        flags |= MAP_METHODS_INTACT;
    }
    let set_iter = vm.intrinsics.set_iterator.proto;
    if creates_set_iterators(vm) && inherits_no_return(vm, set_iter) {
        flags |= SET_INTACT;
    }
    if flags & SET_INTACT != 0 && set_iter.is_some_and(|it| inherits_iterator_self(vm, it)) {
        flags |= SET_ITER_SELF_INTACT;
    }
    if flags & SET_ITER_SELF_INTACT != 0 && let Some(sp) = vm.intrinsics.set_proto
        && holds_method(vm, sp, Atom::KEYS, vm.intrinsics.set_values)
        && holds_method(vm, sp, Atom::VALUES, vm.intrinsics.set_values)
        && holds_native(vm, sp, Atom::ENTRIES, collections::set_entries) {
        flags |= SET_METHODS_INTACT;
    }
    let string_iter =
        super::super::gen_impl::hidden_global(vm, "__ks_string_iter_proto")
            .and_then(Value::as_object);
    if creates_string_iterators(vm, string_iter) && inherits_no_return(vm, string_iter) {
        flags |= STRING_INTACT;
    }
    let (species_flags, array_ctor) = array::check_array_protocol_flags(vm, arrays);
    flags |= species_flags;
    watch_opt(vm, Some(arrays), species_flags & ARRAY_CONCAT_INTACT == 0);
    watch_opt(vm, array_ctor, true);
    watch_opt(vm, Some(array_iter), false);
    let map_proto = vm.intrinsics.map_proto;
    watch_opt(vm, map_proto, true);
    watch_opt(vm, map_iter, false);
    let set_proto = vm.intrinsics.set_proto;
    watch_opt(vm, set_proto, true);
    watch_opt(vm, set_iter, false);
    let string_proto = vm.intrinsics.string_proto;
    watch_opt(vm, string_proto, false);
    watch_opt(vm, string_iter, false);
    let ta_proto = vm.intrinsics.typed_array_proto;
    watch_opt(vm, ta_proto, false);
    for sub in vm.intrinsics.typed_array_protos.into_iter().flatten() {
        ic::watch(vm, sub, Some(sub));
    }
    let (ta_species_ok, ta_base) = check_typed_array_species(vm);
    if ta_species_ok {
        flags |= TYPED_ARRAY_SPECIES_INTACT;
    }
    watch_opt(vm, ta_base, true);
    for ctor in vm.intrinsics.typed_array_ctors.into_iter().flatten() {
        ic::watch(vm, ctor, Some(ctor));
    }
    let gen_proto = vm.intrinsics.generator.proto;
    if let Some(gen_proto) = gen_proto
        && generators_intact(vm, gen_proto)
    {
        flags |= GENERATOR_INTACT;
        if holds_method(vm, gen_proto, Atom::RETURN, vm.intrinsics.generator_return) {
            flags |= GENERATOR_RETURN_INTACT;
        }
    }
    watch_opt(vm, gen_proto, false);
    let async_gen_proto = vm.intrinsics.async_generator.proto;
    if let Some(async_gen_proto) = async_gen_proto
        && async_generators_intact(vm, async_gen_proto)
    {
        flags |= ASYNC_GENERATOR_INTACT;
    }
    watch_opt(vm, async_gen_proto, false);
    let regexp_iter = vm.intrinsics.regexp_iterator.proto;
    if let Some(regexp_iter) = regexp_iter
        && holds_method(
            vm,
            regexp_iter,
            Atom::NEXT,
            vm.intrinsics.regexp_iterator.next,
        )
        && inherits_iterator_self(vm, regexp_iter)
        && inherits_no_return(vm, Some(regexp_iter))
    {
        flags |= REGEXP_ITER_SELF_INTACT;
    }
    watch_opt(vm, regexp_iter, false);
    let epoch = vm.heap.shapes.global_proto_epoch();
    vm.array_iteration = Some((epoch, arrays, flags));
    flags
}

fn holds_method(vm: &Vm, owner: ObjectId, name: Atom, expected: Option<ObjectId>) -> bool {
    own_entry(vm, owner, name).is_some_and(|entry| {
        !entry.flags.is_accessor() && entry.value.is_object() && entry.value.as_object() == expected
    })
}

#[rustfmt::skip]
fn holds_native(vm: &Vm, owner: ObjectId, name: Atom, func: crate::vm::NativeFnPtr) -> bool {
    own_entry(vm, owner, name).is_some_and(|entry| {
        !entry.flags.is_accessor() && entry.value.as_object().is_some_and(|id| {
            let header = vm.heap.header(id);
            header.kind == ObjectKind::NativeFn
                && vm.natives.get(header.aux_u32 as usize)
                    .is_some_and(|native| core::ptr::fn_addr_eq(native.func, func))
        })
    })
}

fn generators_intact(vm: &Vm, gen_proto: ObjectId) -> bool {
    let header = vm.heap.header(gen_proto);
    let Some(iter_proto) = header.proto else {
        return false;
    };
    header.kind == ObjectKind::Ordinary
        && holds_method(vm, gen_proto, Atom::NEXT, vm.intrinsics.generator.next)
        && own_entry(vm, gen_proto, iterator_atom()).is_none()
        && vm.heap.header(iter_proto).kind == ObjectKind::Ordinary
        && holds_method(vm, iter_proto, iterator_atom(), vm.intrinsics.iterator_self)
}

fn async_generators_intact(vm: &Vm, async_gen_proto: ObjectId) -> bool {
    let header = vm.heap.header(async_gen_proto);
    let Some(async_iter_proto) = header.proto else {
        return false;
    };
    let async_iter = Atom::from_symbol(SYMBOL_ASYNC_ITERATOR);
    header.kind == ObjectKind::Ordinary
        && holds_method(
            vm,
            async_gen_proto,
            Atom::NEXT,
            vm.intrinsics.async_generator.next,
        )
        && own_entry(vm, async_gen_proto, async_iter).is_none()
        && vm.heap.header(async_iter_proto).kind == ObjectKind::Ordinary
        && holds_method(
            vm,
            async_iter_proto,
            async_iter,
            vm.intrinsics.async_iterator_self,
        )
}

fn creates_iterators_with(
    vm: &Vm,
    proto: Option<ObjectId>,
    method: Option<ObjectId>,
    iter_proto: Option<ObjectId>,
    next: Option<ObjectId>,
) -> bool {
    let Some(proto) = proto else {
        return false;
    };
    holds_method(vm, proto, iterator_atom(), method)
        && iter_proto.is_some_and(|p| holds_method(vm, p, Atom::NEXT, next))
}

pub(super) fn creates_iterators(vm: &Vm) -> bool {
    let ids = vm.intrinsics.array_iterator;
    creates_iterators_with(
        vm,
        vm.intrinsics.array_proto,
        vm.intrinsics.array_values,
        ids.proto,
        ids.next,
    )
}

fn creates_map_iterators(vm: &Vm) -> bool {
    let ids = vm.intrinsics.map_iterator;
    creates_iterators_with(
        vm,
        vm.intrinsics.map_proto,
        vm.intrinsics.map_entries,
        ids.proto,
        ids.next,
    )
}

fn creates_set_iterators(vm: &Vm) -> bool {
    let ids = vm.intrinsics.set_iterator;
    creates_iterators_with(
        vm,
        vm.intrinsics.set_proto,
        vm.intrinsics.set_values,
        ids.proto,
        ids.next,
    )
}

fn inherits_iterator_self(vm: &Vm, iter_proto: ObjectId) -> bool {
    let header = vm.heap.header(iter_proto);
    if header.kind != ObjectKind::Ordinary {
        return false;
    }
    if let Some(entry) = own_entry(vm, iter_proto, iterator_atom()) {
        return !entry.flags.is_accessor()
            && entry.value.is_object()
            && entry.value.as_object() == vm.intrinsics.iterator_self;
    }
    let Some(base) = header.proto else {
        return false;
    };
    vm.heap.header(base).kind == ObjectKind::Ordinary
        && holds_method(vm, base, iterator_atom(), vm.intrinsics.iterator_self)
}

fn typed_arrays_intact(vm: &Vm) -> bool {
    let Some(ta_proto) = vm.intrinsics.typed_array_proto else {
        return false;
    };
    if !holds_method(
        vm,
        ta_proto,
        iterator_atom(),
        vm.intrinsics.typed_array_values,
    ) {
        return false;
    }
    vm.intrinsics
        .typed_array_protos
        .iter()
        .flatten()
        .all(|&sub| {
            let header = vm.heap.header(sub);
            header.kind == ObjectKind::Ordinary
                && header.proto == Some(ta_proto)
                && own_entry(vm, sub, iterator_atom()).is_none()
        })
}

pub(super) fn inherits_no_return(vm: &Vm, start: Option<ObjectId>) -> bool {
    let mut current = start;
    while let Some(id) = current {
        let header = vm.heap.header(id);
        if header.kind != ObjectKind::Ordinary || own_entry(vm, id, Atom::RETURN).is_some() {
            return false;
        }
        current = header.proto;
    }
    true
}

/// Remembers an iterator prototype while its `next` method is still the original.
pub(crate) fn iterator_ids(vm: &Vm, proto: ObjectId) -> IteratorIds {
    let next = own_entry(vm, proto, Atom::NEXT).and_then(|entry| entry.value.as_object());
    IteratorIds {
        proto: Some(proto),
        next,
    }
}

/// Whether a typed array with no own `Symbol.iterator` still iterates the way arrays do.
pub(crate) fn plain_typed_array(vm: &mut Vm, id: ObjectId) -> bool {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::TypedArray
        || (header.shape != ShapeId::EMPTY && own_entry(vm, id, iterator_atom()).is_some())
        || !is_intact(vm)
    {
        return false;
    }
    let (Some(proto), Some(shared)) = (header.proto, vm.intrinsics.typed_array_proto) else {
        return false;
    };
    vm.intrinsics.typed_array_protos.contains(&Some(proto))
        && holds_method(
            vm,
            shared,
            iterator_atom(),
            vm.intrinsics.typed_array_values,
        )
}

/// The length of a plain object that iterates its dense elements as `arguments` does: it has
/// the built-in array iterator as an own property and a `length` that matches its elements.
pub(crate) fn plain_array_like_len(vm: &mut Vm, id: ObjectId) -> Option<u32> {
    let header = vm.heap.header(id);
    // A mapped arguments object keeps its live values in upvalue cells, so its elements are
    // stale; nothing that reads the elements directly may take it.
    let mapped = header.kind != ObjectKind::Ordinary || crate::vm::arguments::has_mapping(vm, id);
    if mapped || header.proto != vm.intrinsics.object_proto {
        return None;
    }
    let (iter, length) = (
        own_entry(vm, id, iterator_atom())?,
        own_entry(vm, id, Atom::LENGTH)?,
    );
    let plain = !iter.flags.is_accessor() && !length.flags.is_accessor();
    if !plain || iter.value.as_object() != vm.intrinsics.array_values || !is_intact(vm) {
        return None;
    }
    let len = u32::try_from(length.value.as_i32()?).ok()?;
    let elements = vm.heap.elements_of(id)?;
    // Every index must hold an own element, or a hole could read one from a prototype.
    let present = (0..len).all(|i| {
        vm.heap
            .elements
            .get_elem(elements, i)
            .is_some_and(|value| !value.is_empty())
    });
    (present && vm.heap.elements.len(elements) == len).then_some(len)
}
