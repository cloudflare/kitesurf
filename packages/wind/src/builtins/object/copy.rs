// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Object.keys`, `values`, `entries` and `assign`. A plain object is listed at once, and the
//! general path looks every key up again, because a getter or a proxy can change what follows.

use alloc::vec;
use alloc::vec::Vec;

use smallvec::SmallVec;

use crate::atom::{Atom, AtomTable};
use crate::builtins::collections::plain_array_values;
use crate::builtins::number::box_primitive;
use crate::builtins::shared::MAX_SHARED_ELEMENTS_LEN;
use crate::builtins::shared::{alloc_shared_array, alloc_shared_owner_empty};
use crate::builtins::{Host, R, arg, fresh_object, make_array, make_array_owned, with_roots};
use crate::heap::{ElementsKind, FLAG_CLEAN, FLAG_EXTENSIBLE, Heap, ObjectKind, SlabClass};
use crate::shape::{MAX_SHAPE_PROPS, PropertyFlags};
use crate::string::StringArena;
use crate::value::{ObjectId, ShapeId, StringId, Value};
use crate::vm::name_lists::{find_own_keys, insert_own_keys, own_shape_keys, plain_assign_count};
use crate::vm::property::{add_property, read_own_slot, write_own_slot};
use crate::vm::{Vm, array_from_values, atom_key_value, new_array, plain_object};

use super::imp::{
    KeyKind, key_kind, key_value, keys_of, nn, own_get, own_key_list, own_lookup, own_set,
    parse_index_string,
};

#[cfg(test)]
mod fast_tests;

/// Copies the cached key array so callers can mutate their result without touching the cache,
/// avoiding per-key atom resolution and hash lookups on every hit.
pub(super) fn keys_fast(vm: &mut Vm, host: Host<'_>, args: &[Value]) -> R<Value> {
    if let Some(id) = arg(args, 0).as_object() {
        let list = copy_cached_keys(vm, id);
        if !list.is_empty() {
            return Ok(list);
        }
    }
    collect_kinds(vm, host, args, 0)
}

/// Allocates an empty array out of line so inlining `copy_cached_keys` into `call_known_slot`
/// does not create a Wasm shadow-stack slot for `ElementsKind`.
#[cold]
#[inline(never)]
fn alloc_empty_keys_array(vm: &mut Vm) -> Value {
    new_array(vm, ElementsKind::Empty)
}

#[inline(always)]
pub(crate) fn copy_cached_keys(vm: &mut Vm, id: ObjectId) -> Value {
    if vm.global_object == Some(id) {
        return Value::EMPTY;
    }
    let Some((word0, word1, word3)) = vm.heap.array_header_words(id) else {
        return Value::EMPTY;
    };
    if ((word3 >> 16) & 0xFF) != ObjectKind::Ordinary as u64 || word1 as u32 != 0 {
        return Value::EMPTY;
    }
    let shape = ShapeId(word0 as u32);
    if shape == ShapeId::EMPTY {
        return alloc_empty_keys_array(vm);
    }
    if shape == ShapeId::DICT {
        return collect_dict_keys_shortcut(vm, (word1 >> 32) as u32);
    }
    let Some((cached, elems)) = find_own_keys(vm, shape) else {
        return Value::EMPTY;
    };
    #[cfg(not(feature = "gc_zeal"))]
    let list = vm
        .heap
        .alloc_shared_class0(cached, elems, vm.intrinsics.array_proto);
    #[cfg(feature = "gc_zeal")]
    let list = alloc_shared_array(vm, cached, elems);
    list
}

#[cold]
#[inline(never)]
fn intern_dict_key_id(
    strings: &mut StringArena,
    key_strings: &mut Vec<StringId>,
    atom: Atom,
    text: &str,
) -> StringId {
    let id = strings.intern_name(text);
    strings.remember_key(id, atom);
    crate::heap::set_key_string(key_strings, atom, id);
    id
}

#[inline(always)]
fn resolve_dict_key_id(
    strings: &mut StringArena,
    key_strings: &mut Vec<StringId>,
    atom: Atom,
    text: &str,
) -> StringId {
    if let Some(static_id) = atom.static_text() {
        return static_id;
    }
    if let Some(cached) = crate::heap::key_string(key_strings, atom) {
        return cached;
    }
    intern_dict_key_id(strings, key_strings, atom, text)
}

#[inline(always)]
fn finish_keys_array(vm: &mut Vm, out: Vec<Value>) -> Value {
    #[cfg(feature = "gc_zeal")]
    {
        let base = vm.enter_roots();
        for &value in &out {
            vm.root_temp(value);
        }
        let kind = if out.len() == 1 {
            ElementsKind::InlineValue(out[0])
        } else {
            ElementsKind::PackedValues(out)
        };
        let array = new_array(vm, kind);
        vm.exit_roots(base);
        array
    }
    #[cfg(not(feature = "gc_zeal"))]
    {
        let kind = if out.len() == 1 {
            ElementsKind::InlineValue(out[0])
        } else {
            ElementsKind::PackedValues(out)
        };
        new_array(vm, kind)
    }
}

/// Lists own enumerable string keys of a plain `ShapeId::DICT` object in insertion order.
/// Returns `Value::EMPTY` on index or private keys so `collect_kinds` handles sorting.
#[inline(never)]
fn collect_dict_keys_shortcut(vm: &mut Vm, aux: u32) -> Value {
    let Heap {
        dicts,
        strings,
        key_strings,
        ..
    } = &mut vm.heap;
    let Some(dict) = dicts.get_raw(aux) else {
        return Value::EMPTY;
    };
    let atoms = &vm.atoms;
    let mut out = Vec::with_capacity(dict.len());
    for entry in dict.iter() {
        let atom = entry.atom;
        if atom.is_symbol() {
            if crate::vm::is_private_atom(atom) {
                return Value::EMPTY;
            }
            continue;
        }
        let Some(text) = atoms.resolve(atom) else {
            return Value::EMPTY;
        };
        if text.as_bytes().first().is_some_and(u8::is_ascii_digit)
            && parse_index_string(text).is_some()
        {
            return Value::EMPTY;
        }
        if !entry.flags.contains(PropertyFlags::ENUMERABLE) {
            continue;
        }
        let id = resolve_dict_key_id(strings, key_strings, atom, text);
        out.push(Value::from_string(id));
    }
    if out.is_empty() {
        return alloc_empty_keys_array(vm);
    }
    finish_keys_array(vm, out)
}

#[cfg(feature = "gc_zeal")]
#[inline(never)]
pub(crate) fn entries_shortcut(_vm: &mut Vm, _id: ObjectId) -> Value {
    Value::EMPTY
}

#[cfg(not(feature = "gc_zeal"))]
#[inline(never)]
pub(crate) fn entries_shortcut(vm: &mut Vm, id: ObjectId) -> Value {
    entries_fast(vm, id).unwrap_or(Value::EMPTY)
}

#[cfg(not(feature = "gc_zeal"))]
#[inline(always)]
fn entries_fast(vm: &mut Vm, id: ObjectId) -> Option<Value> {
    if vm.global_object == Some(id) {
        return None;
    }
    let (word0, word1, word3) = vm.heap.array_header_words(id)?;
    if ((word3 >> 16) & 0xFF) != ObjectKind::Ordinary as u64 || word1 as u32 != 0 {
        return None;
    }
    let shape = ShapeId(word0 as u32);
    if shape == ShapeId::EMPTY {
        return Some(new_array(vm, ElementsKind::Empty));
    }
    let count = vm.heap.shapes.plain_spread_count(shape)?;
    let len = usize::from(count);
    if len == 0 {
        return Some(new_array(vm, ElementsKind::Empty));
    }
    if len > 8 {
        return None;
    }
    let (_, key_elems) = find_own_keys(vm, shape)?;
    let inline_cap = ((word3 >> 24) & 0xFF) as usize;
    if len <= inline_cap {
        if len == 3 {
            return vm
                .heap
                .alloc_entry_arrays_three(id, key_elems, vm.intrinsics.array_proto);
        }
        return vm
            .heap
            .alloc_entry_arrays_inline(id, key_elems, len, vm.intrinsics.array_proto);
    }
    entries_fast_overflow(vm, id, key_elems, len)
}

#[cfg(not(feature = "gc_zeal"))]
#[cold]
#[inline(never)]
fn entries_fast_overflow(
    vm: &mut Vm,
    id: ObjectId,
    key_elems: crate::value::ElementsId,
    len: usize,
) -> Option<Value> {
    let mut keys = [Value::UNDEFINED; 8];
    let Some(crate::heap::DenseView::Values(slice)) = vm.heap.elements.get_dense(key_elems) else {
        return None;
    };
    if slice.len() != len {
        return None;
    }
    keys[..len].copy_from_slice(slice);
    let header = vm.heap.header(id);
    let mut vals = [Value::UNDEFINED; 8];
    for (slot, dst) in vals.iter_mut().take(len).enumerate() {
        *dst = read_own_slot(vm, id, header, slot as u16);
    }
    Some(
        vm.heap
            .alloc_entry_arrays(&keys[..len], &vals[..len], vm.intrinsics.array_proto),
    )
}

// Copies inline property slots of a plain ordinary object directly into a dense array
// once `find_own_keys` has verified the shape has no index keys, private slots, or accessors.
#[inline(never)]
pub(crate) fn values_shortcut(vm: &mut Vm, id: ObjectId) -> Value {
    if vm.global_object == Some(id) {
        return Value::EMPTY;
    }
    let Some((word0, word1, word3)) = vm.heap.array_header_words(id) else {
        return Value::EMPTY;
    };
    if ((word3 >> 16) & 0xFF) != ObjectKind::Ordinary as u64 || word1 as u32 != 0 {
        return Value::EMPTY;
    }
    let shape = ShapeId(word0 as u32);
    if shape == ShapeId::EMPTY {
        return alloc_empty_keys_array(vm);
    }
    let Some(count) = vm.heap.shapes.plain_spread_count(shape) else {
        return Value::EMPTY;
    };
    if find_own_keys(vm, shape).is_none() {
        return Value::EMPTY;
    }
    let len = usize::from(count);
    if len == 0 {
        return alloc_empty_keys_array(vm);
    }
    let inline_cap = ((word3 >> 24) & 0xFF) as usize;
    if len == 1 && inline_cap >= 1 {
        let value = vm.heap.inline_value(id, 0);
        #[cfg(feature = "gc_zeal")]
        {
            let base = vm.enter_roots();
            vm.root_temp(value);
            let array = new_array(vm, ElementsKind::InlineValue(value));
            vm.exit_roots(base);
            return array;
        }
        #[cfg(not(feature = "gc_zeal"))]
        {
            return new_array(vm, ElementsKind::InlineValue(value));
        }
    }
    if len <= inline_cap {
        let start = id.raw() as usize + 2;
        let granules = len.div_ceil(2);
        let Some(cells) = vm.heap.cells.get(start..start + granules) else {
            return Value::EMPTY;
        };
        let mut out = Vec::with_capacity(len);
        let pairs = len / 2;
        for &[v0, v1] in &cells[..pairs] {
            out.push(Value(v0));
            out.push(Value(v1));
        }
        if len & 1 != 0 {
            out.push(Value(cells[pairs][0]));
        }
        return finish_keys_array(vm, out);
    }
    let header = vm.heap.header(id);
    let mut out = Vec::with_capacity(len);
    for slot in 0..len {
        out.push(read_own_slot(vm, id, header, slot as u16));
    }
    finish_keys_array(vm, out)
}

/// Builds `Object.fromEntries` for an intact plain `Map` or a small dense array of dense pairs.
/// Returns `None` so exotic iterables, index keys, and side effects stay on the general path.
pub(super) fn from_entries_fast(vm: &mut Vm, host: Host<'_>, iterable: Value) -> R<Option<Value>> {
    let Some(id) = iterable.as_object() else {
        return Ok(None);
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Map {
        return Ok(from_entries_map_fast(vm, iterable, id));
    }
    if header.kind != ObjectKind::Array {
        return Ok(None);
    }
    let Some(elements) = header.elements else {
        return Ok(None);
    };
    if vm.heap.elements.len(elements) > 8 {
        return Ok(None);
    }
    let Some(values) = plain_array_values(vm, iterable) else {
        return Ok(None);
    };
    with_roots(vm, |vm| {
        vm.root_temp(iterable);
        let mut pairs: SmallVec<[(Atom, Value); 8]> = SmallVec::with_capacity(values.len());
        for &entry in &values {
            let Some(entry_id) = entry.as_object() else {
                return Ok(None);
            };
            let pair = vm.heap.header(entry_id);
            if pair.kind != ObjectKind::Array || pair.shape != ShapeId::DENSE_ARRAY {
                return Ok(None);
            }
            let Some(pe) = pair.elements else {
                return Ok(None);
            };
            let (Some(key), Some(value)) = (
                vm.heap.elements.get_elem(pe, 0),
                vm.heap.elements.get_elem(pe, 1),
            ) else {
                return Ok(None);
            };
            if key.is_empty() || value.is_empty() {
                return Ok(None);
            }
            let primitive = key.as_string().is_some()
                || key.as_symbol().is_some()
                || key.is_i32()
                || key.is_f64();
            if !primitive {
                return Ok(None);
            }
            let KeyKind::Atom(atom) = key_kind(vm, &mut *host, key)? else {
                return Ok(None);
            };
            vm.root_atom(atom);
            pairs.push((atom, value));
        }
        let result_id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class3,
            ShapeId::EMPTY,
            vm.intrinsics.object_proto,
        );
        let result = Value::from_object(result_id);
        vm.root_temp(result);
        let inline = usize::from(SlabClass::Class3.inline_slots());
        if pairs.len() > inline
            && vm
                .heap
                .reserve_outside_exact(result_id, pairs.len() - inline)
                .is_none()
        {
            return Ok(None);
        }
        let mut seen: SmallVec<[(Atom, u16); 8]> = SmallVec::new();
        for (atom, value) in pairs {
            if let Some(&(_, offset)) = seen.iter().find(|(name, _)| *name == atom) {
                write_own_slot(vm, result_id, offset, value)?;
                continue;
            }
            let offset = seen.len() as u16;
            add_property(vm, result_id, atom, PropertyFlags::DEFAULT, value)?;
            if vm.heap.header(result_id).shape == ShapeId::DICT {
                return Ok(None);
            }
            seen.push((atom, offset));
        }
        Ok(Some(result))
    })
}

/// Reads entries directly from an intact `Map` with non-index string or symbol keys so callers
/// avoid allocating a map iterator, pair arrays, and step objects for every entry.
#[inline(never)]
fn from_entries_map_fast(vm: &mut Vm, iterable: Value, id: ObjectId) -> Option<Value> {
    if !crate::vm::is_plain_map(vm, id) {
        return None;
    }
    let payload = vm.heap.header(id).payload as u32;
    let len = if payload == 0 {
        0
    } else {
        vm.heap.maps.get_raw(payload).map_or(0, |table| table.len())
    };
    if len == 0 {
        let empty = vm.alloc_ordinary_empty(SlabClass::Class0, vm.intrinsics.object_proto);
        return Some(Value::from_object(empty));
    }
    if len > usize::from(MAX_SHAPE_PROPS) {
        return None;
    }
    let mut values: SmallVec<[Value; 16]> = SmallVec::with_capacity(len);
    let shape = collect_map_shape_and_values(vm, payload, &mut values)?;
    alloc_shaped_from_values(vm, iterable, shape, &values)
}

fn collect_map_shape_and_values(
    vm: &mut Vm,
    payload: u32,
    out: &mut SmallVec<[Value; 16]>,
) -> Option<ShapeId> {
    let Heap {
        maps,
        strings,
        shapes,
        ..
    } = &mut vm.heap;
    let atoms = &mut vm.atoms;
    let table = maps.get_raw(payload)?;
    let mut shape = ShapeId::EMPTY;
    for &(key, value) in table.entries() {
        if key.is_empty() {
            continue;
        }
        let atom = map_key_atom(strings, atoms, key)?;
        let next = shapes.transition_bounded(shape, atom, PropertyFlags::DEFAULT);
        if next == ShapeId::DICT {
            return None;
        }
        shape = next;
        out.push(value);
    }
    Some(shape)
}

/// Restricts the fast path to non-index string and symbol keys because `Map` deduplicates them
/// losslessly by UTF-16 or identity, guaranteeing unique shape transitions without side effects.
#[inline(always)]
fn map_key_atom(strings: &mut StringArena, atoms: &mut AtomTable, key: Value) -> Option<Atom> {
    if let Some(str_id) = key.as_string() {
        let atom = match strings.key_atom(str_id) {
            Some(atom) => atom,
            None => strings.lookup_and_remember(str_id, |text| {
                let (atom, _) = atoms.enter(text);
                (Some(atom), atom)
            }),
        };
        let text = atoms.resolve(atom)?;
        if text.as_bytes().first().is_some_and(u8::is_ascii_digit)
            && parse_index_string(text).is_some()
        {
            return None;
        }
        return Some(atom);
    }
    key.as_symbol().map(Atom::from_symbol)
}

/// Allocates the result at its final slab class and writes slots directly before setting the
/// shape, rooting `iterable` under `gc_zeal` so every copied map value stays alive.
fn alloc_shaped_from_values(
    vm: &mut Vm,
    iterable: Value,
    shape: ShapeId,
    values: &[Value],
) -> Option<Value> {
    let len = values.len();
    let class = SlabClass::for_prop_count(len as u16);
    #[cfg(feature = "gc_zeal")]
    let result_id = {
        let base = vm.enter_roots();
        vm.root_temp(iterable);
        let id = vm.alloc_ordinary_empty(class, vm.intrinsics.object_proto);
        vm.exit_roots(base);
        id
    };
    #[cfg(not(feature = "gc_zeal"))]
    let result_id = {
        let _ = iterable;
        vm.alloc_ordinary_empty(class, vm.intrinsics.object_proto)
    };
    let inline_cap = usize::from(class.inline_slots());
    for (slot, &value) in values.iter().take(inline_cap).enumerate() {
        vm.heap.set_inline_fresh(result_id, slot as u8, value);
    }
    if len > inline_cap {
        let extra = len - inline_cap;
        vm.heap.reserve_outside_exact(result_id, extra)?;
        for (idx, &value) in values[inline_cap..].iter().enumerate() {
            vm.heap.set_outside_admitted(result_id, idx as u32, value);
        }
    }
    vm.heap.set_shape_admitted(result_id, shape);
    Some(Value::from_object(result_id))
}

/// Lists the enumerable string keys (`mode` 0), their values (1) or pairs of both (2), as
/// `Object.keys`, `Object.values` and `Object.entries` do.
pub(super) fn collect_kinds(vm: &mut Vm, host: Host<'_>, args: &[Value], mode: u8) -> R<Value> {
    let target = nn(arg(args, 0))?;
    with_roots(vm, |vm| {
        vm.root_temp(target);
        if let Some(id) = target.as_object()
            && let Some(list) = collect_plain(vm, id, mode)?
        {
            return Ok(list);
        }
        let mut out = Vec::new();
        for key in keys_of(vm, host, target, false)? {
            if !is_enumerable(vm, host, target, key)? {
                continue;
            }
            let value = if mode == 0 {
                key_value(vm, key)
            } else {
                own_get(vm, host, target, key)?
            };
            vm.root_temp(value);
            if mode != 2 {
                out.push(value);
                continue;
            }
            let name = key_value(vm, key);
            vm.root_temp(name);
            let pair = make_array(vm, &[name, value])?;
            vm.root_temp(pair);
            out.push(pair);
        }
        make_array_owned(vm, out)
    })
}

/// Whether the property is still there and enumerable.
/// Missing and non-enumerable keys both answer false.
fn is_enumerable(vm: &mut Vm, host: Host<'_>, target: Value, key: KeyKind) -> R<bool> {
    let entry = own_lookup(vm, host, target, key)?;
    Ok(entry.is_some_and(|entry| entry.flags.contains(PropertyFlags::ENUMERABLE)))
}

/// Lists a plain object at once, unless a getter could change it in between.
/// Its keys are strings that all objects share.
fn collect_plain(vm: &mut Vm, id: ObjectId, mode: u8) -> R<Option<Value>> {
    if let Some(list) = collect_shaped(vm, id, mode)? {
        return Ok(Some(list));
    }
    let Some(properties) = plain_object::enumerable_properties(vm, id) else {
        return Ok(None);
    };
    if mode != 0
        && properties
            .iter()
            .any(|property| property.flags.is_accessor())
    {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(properties.len());
    for property in properties {
        if mode == 1 {
            out.push(property.value);
            continue;
        }
        let key = atom_key_value(vm, property.name);
        if mode == 0 {
            out.push(key);
            continue;
        }
        let pair = array_from_values(vm, &[key, property.value]);
        vm.root_temp(pair);
        out.push(pair);
    }
    make_array_owned(vm, out).map(Some)
}

fn collect_shaped(vm: &mut Vm, id: ObjectId, mode: u8) -> R<Option<Value>> {
    if vm.global_object == Some(id) {
        return Ok(None);
    }
    let header = vm.heap.header(id);
    let has_elements = header
        .elements
        .and_then(|raw| vm.heap.elements.get(raw))
        .is_some_and(|elements| !elements.is_empty());
    if header.kind != ObjectKind::Ordinary || has_elements {
        return Ok(None);
    }
    if header.shape == ShapeId::EMPTY {
        return Ok(Some(new_array(vm, ElementsKind::Empty)));
    }
    let Some(keys) = own_shape_keys(vm, header.shape) else {
        return Ok(None);
    };
    if keys.is_empty() {
        return Ok(Some(new_array(vm, ElementsKind::Empty)));
    }
    if mode == 1 {
        let mut out = Vec::with_capacity(keys.len());
        for key in keys.iter() {
            out.push(read_own_slot(vm, id, header, key.offset));
        }
        let result = make_array_owned(vm, out)?;
        if vm.heap.shapes.plain_spread_count(header.shape).is_some()
            && keys.len() <= MAX_SHARED_ELEMENTS_LEN
            && find_own_keys(vm, header.shape).is_none()
        {
            vm.root_temp(result);
            let mut cached_names = Vec::with_capacity(keys.len());
            for key in keys.iter() {
                let name = atom_key_value(vm, key.atom);
                if name.as_string().is_some_and(StringId::is_gc_managed) {
                    vm.root_temp(name);
                }
                cached_names.push(name);
            }
            let owner = alloc_shared_owner_empty(vm);
            let kind = if cached_names.len() == 1 {
                ElementsKind::InlineValue(cached_names[0])
            } else {
                ElementsKind::PackedValues(cached_names)
            };
            let elements = vm.heap.alloc_elements(kind);
            vm.heap.elements.mark_shared(elements);
            let mut owner_header = vm.heap.header(owner);
            owner_header.elements = Some(elements);
            vm.heap.set_header(owner, &owner_header);
            insert_own_keys(vm, header.shape, owner, elements);
        }
        return Ok(Some(result));
    }
    let cache_keys = mode == 2
        && keys.len() <= MAX_SHARED_ELEMENTS_LEN
        && find_own_keys(vm, header.shape).is_none();
    let mut cached_names = if cache_keys {
        Vec::with_capacity(keys.len())
    } else {
        Vec::new()
    };
    let mut out = Vec::with_capacity(keys.len());
    for key in keys.iter() {
        let name = atom_key_value(vm, key.atom);
        if name.as_string().is_some_and(StringId::is_gc_managed) {
            vm.root_temp(name);
        }
        if mode == 2 {
            if cache_keys {
                cached_names.push(name);
            }
            let value = read_own_slot(vm, id, header, key.offset);
            let pair = new_array(vm, ElementsKind::PackedValues(vec![name, value]));
            vm.root_temp(pair);
            out.push(pair);
            continue;
        }
        out.push(name);
    }
    if mode == 2 {
        let result = new_array(vm, ElementsKind::PackedValues(out));
        if cache_keys {
            vm.root_temp(result);
            let owner = alloc_shared_owner_empty(vm);
            let kind = if cached_names.len() == 1 {
                ElementsKind::InlineValue(cached_names[0])
            } else {
                ElementsKind::PackedValues(cached_names)
            };
            let elements = vm.heap.alloc_elements(kind);
            vm.heap.elements.mark_shared(elements);
            let mut owner_header = vm.heap.header(owner);
            owner_header.elements = Some(elements);
            vm.heap.set_header(owner, &owner_header);
            insert_own_keys(vm, header.shape, owner, elements);
        }
        return Ok(Some(result));
    }
    if out.len() > MAX_SHARED_ELEMENTS_LEN {
        return Ok(Some(new_array(vm, ElementsKind::PackedValues(out))));
    }
    let owner = alloc_shared_owner_empty(vm);
    let kind = if out.len() == 1 {
        ElementsKind::InlineValue(out[0])
    } else {
        ElementsKind::PackedValues(out)
    };
    let elements = vm.heap.alloc_elements(kind);
    let mut owner_header = vm.heap.header(owner);
    owner_header.elements = Some(elements);
    vm.heap.set_header(owner, &owner_header);
    let result = alloc_shared_array(vm, owner, elements);
    insert_own_keys(vm, header.shape, owner, elements);
    Ok(Some(result))
}

pub(super) fn assign(vm: &mut Vm, host: Host<'_>, args: &[Value]) -> R<Value> {
    let target = nn(arg(args, 0))?;
    let target = if target.is_object() {
        target
    } else {
        box_primitive(vm, host, target)?
    };
    if args.len() == 2
        && let (Some(dest), Some(from)) = (target.as_object(), args[1].as_object())
        && assign_empty_plain(vm, dest, from)
    {
        return Ok(target);
    }
    with_roots(vm, |vm| {
        vm.root_temp(target);
        for &source in args.iter().skip(1) {
            if source.is_nullish() {
                continue;
            }
            vm.root_temp(source);
            if assign_plain(vm, host, target, source)? {
                continue;
            }
            let keys = own_key_list(vm, host, source)?;
            for &key in &keys {
                if let KeyKind::Atom(atom) = key {
                    vm.root_atom(atom);
                }
            }
            for key in keys {
                assign_key(vm, host, target, source, key)?;
            }
        }
        Ok(target)
    })
}

/// Lists a plain source shape for assign_plain and reserves the outside slots it may need.
/// Returns None when either side needs the general property-by-property path.
fn plain_assign_keys(
    vm: &mut Vm,
    id: ObjectId,
    from: ObjectId,
) -> Option<SmallVec<[(Atom, u16); 8]>> {
    if vm.global_object == Some(id) || vm.global_object == Some(from) {
        return None;
    }
    let (src, dst) = (vm.heap.header(from), vm.heap.header(id));
    let plain = src.kind == ObjectKind::Ordinary
        && src.elements.is_none()
        && dst.kind == ObjectKind::Ordinary
        && dst.elements.is_none()
        && dst.shape != ShapeId::DICT
        && dst.shape != ShapeId::PROXY
        && (dst.shape == ShapeId::EMPTY || dst.shape.is_dynamic());
    if !plain {
        return None;
    }
    let keys = plain_object::plain_slots(vm, src.shape)?;
    let inline = u16::from(dst.inline_cap);
    let used = if dst.shape == ShapeId::EMPTY {
        0
    } else {
        vm.heap
            .shapes
            .shape(dst.shape)
            .map_or(0, |s| s.prop_count())
    };
    let needed = usize::from(used.saturating_sub(inline))
        + keys
            .len()
            .saturating_sub(usize::from(inline.saturating_sub(used)));
    if needed > vm.heap.outside_room(id) {
        let _ = vm.heap.reserve_outside_exact(id, needed);
    }
    Some(keys)
}

/// Copies the properties of a plain object. After the first one that calls something, the
/// source may have changed, so all others are looked up again.
fn assign_plain(vm: &mut Vm, host: Host<'_>, target: Value, source: Value) -> R<bool> {
    let (Some(id), Some(from)) = (target.as_object(), source.as_object()) else {
        return Ok(false);
    };
    if assign_empty_plain(vm, id, from) {
        return Ok(true);
    }
    if assign_merge_plain(vm, id, from) {
        return Ok(true);
    }
    if let Some(keys) = plain_assign_keys(vm, id, from) {
        let mut called = false;
        for (index, &(atom, offset)) in keys.iter().enumerate() {
            if called {
                assign_key(vm, host, target, source, KeyKind::Atom(atom))?;
                continue;
            }
            let value = read_own_slot(vm, from, vm.heap.header(from), offset);
            if plain_object::assign(vm, id, atom, value) {
                continue;
            }
            for &(rest, _) in keys.iter().skip(index) {
                vm.root_atom(rest);
            }
            called = true;
            assign_key(vm, host, target, source, KeyKind::Atom(atom))?;
        }
        return Ok(true);
    }
    let Some(properties) = plain_object::own_properties(vm, from) else {
        return Ok(false);
    };
    let mut called = false;
    for index in 0..properties.len() {
        let property = properties[index];
        if !called && !property.flags.contains(PropertyFlags::ENUMERABLE) {
            continue;
        }
        if !called {
            let calls = property.flags.is_accessor()
                || !plain_object::assign(vm, id, property.name, property.value);
            if calls {
                for rest in properties.iter().skip(index) {
                    vm.root_atom(rest.name);
                }
            }
            called = calls;
        }
        if called {
            let key = KeyKind::Atom(property.name);
            assign_key(vm, host, target, source, key)?;
        }
    }
    Ok(true)
}

#[inline(always)]
fn assign_empty_plain_inner(vm: &mut Vm, dest: ObjectId, source: ObjectId) -> bool {
    if vm.global_object == Some(dest) || vm.global_object == Some(source) {
        return false;
    }
    let src = vm.heap.header(source);
    let dst = vm.heap.header(dest);
    if src.kind != ObjectKind::Ordinary
        || src.elements.is_some()
        || dst.kind != ObjectKind::Ordinary
        || dst.flags != FLAG_EXTENSIBLE
        || dst.elements.is_some()
        || dst.shape != ShapeId::EMPTY
        || dst.aux != 0
    {
        return false;
    }
    if src.shape == ShapeId::EMPTY {
        return true;
    }
    let Some(count) = plain_assign_count(vm, src.shape, dst.proto) else {
        return false;
    };
    let inline = count.min(u16::from(dst.inline_cap));
    if inline == count && u16::from(src.inline_cap) >= inline {
        vm.heap
            .copy_inline_and_shape(dest, source, inline, src.shape);
        return true;
    }
    if inline < count
        && vm
            .heap
            .reserve_outside_exact(dest, usize::from(count - inline))
            .is_none()
    {
        return false;
    }
    for offset in 0..inline {
        let value = read_own_slot(vm, source, src, offset);
        vm.heap.set_inline_value(dest, offset as u8, value);
    }
    for offset in inline..count {
        let value = read_own_slot(vm, source, src, offset);
        let index = u32::from(offset - inline);
        vm.heap.set_outside_value(dest, index, value);
    }
    vm.heap.set_shape(dest, src.shape);
    true
}

/// Copies all own slots and the shape of `source` onto an empty ordinary `dest`.
/// Returns false when prototypes, flags or keys require property-by-property assignment.
#[inline(never)]
pub(crate) fn assign_empty_plain(vm: &mut Vm, dest: ObjectId, source: ObjectId) -> bool {
    assign_empty_plain_inner(vm, dest, source)
}

const MAX_BATCH_ASSIGN: usize = 16;

// Computes target shape and destination slot offsets for merging `src_shape` onto `base_shape`
// without mutating any object, so callers can bail out cleanly on non-writable overlaps or DICT.
#[inline(always)]
fn plan_shape_merge(
    vm: &mut Vm,
    base_shape: ShapeId,
    base_count: u16,
    src_shape: ShapeId,
    src_count: u16,
    dst_offsets: &mut [u16; MAX_BATCH_ASSIGN],
) -> Option<(ShapeId, u16)> {
    let len = usize::from(src_count);
    if len > MAX_BATCH_ASSIGN {
        return None;
    }
    let mut atoms = [Atom::INVALID; MAX_BATCH_ASSIGN];
    let mut cursor = src_shape;
    let mut pos = len;
    while pos > 0 {
        let node = vm.heap.shapes.shape(cursor)?;
        pos -= 1;
        atoms[pos] = node.last_atom();
        cursor = node.parent().unwrap_or(ShapeId::EMPTY);
    }
    let mut cur_shape = base_shape;
    let mut next_offset = base_count;
    for i in 0..len {
        let atom = atoms[i];
        if let Some(next) = vm
            .heap
            .shapes
            .find_transition(cur_shape, atom, PropertyFlags::DEFAULT)
        {
            dst_offsets[i] = next_offset;
            next_offset += 1;
            cur_shape = next;
        } else if let Some(existing) = vm.heap.shapes.lookup(cur_shape, atom) {
            if !existing.flags.is_writable() || existing.flags.is_accessor() {
                return None;
            }
            dst_offsets[i] = existing.offset;
        } else {
            let next = vm
                .heap
                .shapes
                .transition_bounded(cur_shape, atom, PropertyFlags::DEFAULT);
            if next == ShapeId::DICT {
                return None;
            }
            dst_offsets[i] = next_offset;
            next_offset += 1;
            cur_shape = next;
        }
    }
    Some((cur_shape, next_offset))
}

#[inline(always)]
fn admit_dest_write(vm: &mut Vm, dest: ObjectId) {
    if let Some(cell) = vm.heap.cells.get(dest.raw() as usize + 1)
        && cell[1] & u64::from(FLAG_CLEAN) != 0
    {
        vm.heap.record_write(dest);
    }
}

#[inline(always)]
fn copy_plain_slots(
    vm: &mut Vm,
    dest: ObjectId,
    dst_inline: u16,
    from: ObjectId,
    src_inline: u16,
    count: u16,
    dst_offsets: &[u16],
) {
    for offset in 0..count {
        let value = if offset < src_inline {
            vm.heap.inline_value(from, offset as u8)
        } else {
            read_own_slot(vm, from, vm.heap.header(from), offset)
        };
        let dst_off = dst_offsets[usize::from(offset)];
        if dst_off < dst_inline {
            vm.heap.set_inline_fresh(dest, dst_off as u8, value);
        } else {
            vm.heap
                .set_outside_admitted(dest, u32::from(dst_off - dst_inline), value);
        }
    }
}

// Merges a plain dynamic source onto an extensible plain dynamic target with one shape plan,
// one outside reservation, and one write-barrier check instead of per-property assignment.
#[inline(never)]
pub(crate) fn assign_merge_plain(vm: &mut Vm, dest: ObjectId, from: ObjectId) -> bool {
    if vm.global_object == Some(dest) || vm.global_object == Some(from) {
        return false;
    }
    let Some((dst_w0, dst_w1, dst_w3)) = vm.heap.array_header_words(dest) else {
        return false;
    };
    let Some((src_w0, src_w1, src_w3)) = vm.heap.array_header_words(from) else {
        return false;
    };
    if ((dst_w3 >> 16) & 0xFF) != ObjectKind::Ordinary as u64
        || dst_w1 as u32 != 0
        || ((dst_w3 as u16) & !FLAG_CLEAN) != FLAG_EXTENSIBLE
        || ((src_w3 >> 16) & 0xFF) != ObjectKind::Ordinary as u64
        || src_w1 as u32 != 0
    {
        return false;
    }
    let dst_shape = ShapeId(dst_w0 as u32);
    let src_shape = ShapeId(src_w0 as u32);
    if !dst_shape.is_dynamic() {
        return false;
    }
    if src_shape == ShapeId::EMPTY {
        return true;
    }
    let dst_proto = ObjectId::from_raw((dst_w0 >> 32) as u32);
    let Some(src_count) = plain_assign_count(vm, src_shape, dst_proto) else {
        return false;
    };
    if dest == from {
        return true;
    }
    let Some(dst_count) = vm.heap.shapes.shape(dst_shape).map(|s| s.prop_count()) else {
        return false;
    };
    let mut dst_offsets = [0u16; MAX_BATCH_ASSIGN];
    let Some((final_shape, final_count)) = plan_shape_merge(
        vm,
        dst_shape,
        dst_count,
        src_shape,
        src_count,
        &mut dst_offsets,
    ) else {
        return false;
    };
    let dst_inline = ((dst_w3 >> 24) & 0xFF) as u16;
    if final_count > dst_inline {
        let needed = usize::from(final_count - dst_inline);
        if needed > vm.heap.outside_room(dest)
            && vm.heap.reserve_outside_exact(dest, needed).is_none()
        {
            return false;
        }
    }
    admit_dest_write(vm, dest);
    let src_inline = ((src_w3 >> 24) & 0xFF) as u16;
    copy_plain_slots(
        vm,
        dest,
        dst_inline,
        from,
        src_inline,
        src_count,
        &dst_offsets,
    );
    vm.heap.set_shape_admitted(dest, final_shape);
    true
}

#[cold]
#[inline(never)]
fn assign_single_plain(vm: &mut Vm, dest: ObjectId, from: ObjectId) -> bool {
    assign_empty_plain(vm, dest, from) || assign_merge_plain(vm, dest, from)
}

// Validates both sources of 3-argument `Object.assign({}, s1, s2)` before mutating `dest`
// so fallback to `object_assign` never observes a half-applied first source.
#[inline(always)]
fn assign_two_sources_inner(vm: &mut Vm, dest: ObjectId, s1: Value, s2: Value) -> bool {
    if s1.is_nullish() {
        if s2.is_nullish() {
            return true;
        }
        return s2
            .as_object()
            .is_some_and(|from2| assign_single_plain(vm, dest, from2));
    }
    if s2.is_nullish() {
        return s1
            .as_object()
            .is_some_and(|from1| assign_single_plain(vm, dest, from1));
    }
    let (Some(from1), Some(from2)) = (s1.as_object(), s2.as_object()) else {
        return false;
    };
    if vm.global_object == Some(dest)
        || vm.global_object == Some(from1)
        || vm.global_object == Some(from2)
    {
        return false;
    }
    let Some((dst_w0, dst_w1, dst_w3)) = vm.heap.array_header_words(dest) else {
        return false;
    };
    let Some((s1_w0, s1_w1, s1_w3)) = vm.heap.array_header_words(from1) else {
        return false;
    };
    let Some((s2_w0, s2_w1, s2_w3)) = vm.heap.array_header_words(from2) else {
        return false;
    };
    if ((dst_w3 >> 16) & 0xFF) != ObjectKind::Ordinary as u64
        || dst_w1 as u32 != 0
        || ((dst_w3 as u16) & !FLAG_CLEAN) != FLAG_EXTENSIBLE
        || ((s1_w3 >> 16) & 0xFF) != ObjectKind::Ordinary as u64
        || s1_w1 as u32 != 0
        || ((s2_w3 >> 16) & 0xFF) != ObjectKind::Ordinary as u64
        || s2_w1 as u32 != 0
    {
        return false;
    }
    let dst_shape = ShapeId(dst_w0 as u32);
    let s1_shape = ShapeId(s1_w0 as u32);
    let s2_shape = ShapeId(s2_w0 as u32);
    if s1_shape == ShapeId::EMPTY {
        return assign_single_plain(vm, dest, from2);
    }
    if s2_shape == ShapeId::EMPTY {
        return assign_single_plain(vm, dest, from1);
    }
    if dst_shape != ShapeId::EMPTY || (dst_w1 >> 32) != 0 {
        return false;
    }
    let dst_proto = ObjectId::from_raw((dst_w0 >> 32) as u32);
    let Some(c1) = plain_assign_count(vm, s1_shape, dst_proto) else {
        return false;
    };
    let Some(c2) = plain_assign_count(vm, s2_shape, dst_proto) else {
        return false;
    };
    let mut dst_offsets = [0u16; MAX_BATCH_ASSIGN];
    let Some((final_shape, final_count)) =
        plan_shape_merge(vm, s1_shape, c1, s2_shape, c2, &mut dst_offsets)
    else {
        return false;
    };
    let dst_inline = ((dst_w3 >> 24) & 0xFF) as u16;
    if final_count > dst_inline
        && vm
            .heap
            .reserve_outside_exact(dest, usize::from(final_count - dst_inline))
            .is_none()
    {
        return false;
    }
    admit_dest_write(vm, dest);
    let s1_inline = ((s1_w3 >> 24) & 0xFF) as u16;
    for offset in 0..c1 {
        let value = if offset < s1_inline {
            vm.heap.inline_value(from1, offset as u8)
        } else {
            read_own_slot(vm, from1, vm.heap.header(from1), offset)
        };
        if offset < dst_inline {
            vm.heap.set_inline_fresh(dest, offset as u8, value);
        } else {
            vm.heap
                .set_outside_admitted(dest, u32::from(offset - dst_inline), value);
        }
    }
    let s2_inline = ((s2_w3 >> 24) & 0xFF) as u16;
    copy_plain_slots(vm, dest, dst_inline, from2, s2_inline, c2, &dst_offsets);
    vm.heap.set_shape_admitted(dest, final_shape);
    true
}

#[inline(never)]
fn assign_two_sources_plain(vm: &mut Vm, dest: ObjectId, s1: Value, s2: Value) -> Value {
    if assign_two_sources_inner(vm, dest, s1, s2) {
        Value::from_object(dest)
    } else {
        Value::EMPTY
    }
}

// Dispatches 2- and 3-argument `Object.assign` from `run_hot` with empty targets inline
// so `call_known_slot` keeps one call and non-empty or 3-arg merges stay out of line.
#[inline(never)]
pub(crate) fn assign_shortcut(vm: &mut Vm, window: usize, argc: u8) -> Value {
    if argc == 2 {
        let Some(&[first, second]) = vm.regs.get(window + 2..window + 4) else {
            return Value::EMPTY;
        };
        let Some(dest) = first.as_object() else {
            return Value::EMPTY;
        };
        if let Some(from) = second.as_object() {
            if assign_empty_plain_inner(vm, dest, from) || assign_merge_plain(vm, dest, from) {
                return first;
            }
            return Value::EMPTY;
        }
        return if second.is_nullish() {
            first
        } else {
            Value::EMPTY
        };
    }
    if argc == 3 {
        let Some(&[first, second, third]) = vm.regs.get(window + 2..window + 5) else {
            return Value::EMPTY;
        };
        let Some(dest) = first.as_object() else {
            return Value::EMPTY;
        };
        return assign_two_sources_plain(vm, dest, second, third);
    }
    Value::EMPTY
}

fn assign_key(vm: &mut Vm, host: Host<'_>, target: Value, source: Value, key: KeyKind) -> R<()> {
    if is_enumerable(vm, host, source, key)? {
        let value = own_get(vm, host, source, key)?;
        vm.root_temp(value);
        own_set(vm, host, target, key, value)?;
    }
    Ok(())
}
