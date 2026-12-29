// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Guarded direct iteration for plain arrays and strings whose built-in iterator is unchanged.

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::heap::{DenseView, ElementsKind, ObjectKind};

const ARRAY_ITER_GLOBALS: [&str; 3] = [
    "__ks_array_iter_fn",
    "__ks_array_iter_proto",
    "__ks_array_iter_next",
];
fn own_data_value(vm: &Vm, id: ObjectId, atom: Atom) -> Option<Value> {
    let entry = crate::builtins::object::own_entry(vm, id, atom)?;
    if entry.flags.is_accessor() {
        return None;
    }
    Some(entry.value)
}

pub(super) fn capture_array_iterator_originals(vm: &mut Vm, host: Host<'_>) {
    let Some(array_proto) = vm.intrinsics.array_proto else {
        return;
    };
    let iter_atom = Atom::from_symbol(SYMBOL_ITERATOR);
    let Some(iter_fn) = own_data_value(vm, array_proto, iter_atom) else {
        return;
    };
    if !is_callable_value(vm, iter_fn) {
        return;
    }
    let base = vm.enter_roots();
    vm.root_temp(iter_fn);
    let Ok(array) = make_array_owned(vm, Vec::new()) else {
        vm.exit_roots(base);
        return;
    };
    vm.root_temp(array);
    let proto_value = vm
        .call_value(iter_fn, array, &[], host)
        .ok()
        .and_then(Value::as_object)
        .and_then(|id| vm.heap.header(id).proto)
        .map(Value::from_object);
    let next_value = proto_value
        .and_then(Value::as_object)
        .and_then(|id| own_data_value(vm, id, Atom::NEXT));
    if let (Some(proto_value), Some(next_value)) = (proto_value, next_value) {
        vm.root_temp(proto_value);
        vm.root_temp(next_value);
        let values = [iter_fn, proto_value, next_value];
        for (name, value) in ARRAY_ITER_GLOBALS.into_iter().zip(values) {
            let atom = vm.atoms.intern(name);
            vm.declare_hidden(atom, value);
        }
    }
    vm.exit_roots(base);
}

/// Copies the elements that iterating `source` yields, when it is an array without holes and the
/// page has not changed how arrays iterate.
pub(crate) fn plain_array_values(vm: &mut Vm, source: Value) -> Option<SmallVec<[Value; 8]>> {
    let id = source.as_object()?;
    if vm.heap.kind_of(id) != ObjectKind::Array || !array_fast_path_ok(vm, id) {
        return None;
    }
    let dense = vm.heap.elements.get(vm.heap.elements_of(id)?)?.as_dense()?;
    let values: SmallVec<[Value; 8]> = match dense {
        DenseView::I32(items) => items.iter().map(|&item| Value::from_i32(item)).collect(),
        DenseView::F64(items) => items.iter().map(|&item| Value::from_f64(item)).collect(),
        DenseView::Values(items) => SmallVec::from_slice(items),
        DenseView::Empty => return None,
    };
    let header = vm.heap.header(id);
    let length = crate::vm::property::current_array_length(vm, id, header, Atom::LENGTH);
    (length.as_f64() == Some(values.len() as f64) && !values.iter().any(|value| value.is_empty()))
        .then_some(values)
}

    let Some(array_proto) = vm.intrinsics.array_proto else {
        return false;
    };
        return false;
    }
    let iter_atom = Atom::from_symbol(SYMBOL_ITERATOR);
        return false;
    }
    let (Some(orig_fn), Some(orig_proto), Some(orig_next)) = (
    ) else {
        return false;
    };
        return false;
    };
    vm.root_temp(adder);
    }
        return false;
    };
    let Some(dense) = kind.as_dense() else {
        return false;
    };
    if let DenseView::Values(items) = dense
        && items.iter().any(|value| value.is_empty())
        return false;
    if dense.is_empty() {
    let added = kind.len() as usize;
    table.reserve(added);
    if !table.is_indexed() && table.len() + added > EAGER_INDEX {
    }
    match kind.as_dense() {
        Some(DenseView::I32(items)) => {
        Some(DenseView::F64(items)) => {
        Some(DenseView::Values(items)) => {
        Some(DenseView::Empty) | None => {}
    vm.root_temp(adder);
    if let Some(map_id) = direct
        && let Some(source) = iterable.as_object()
        && copy_plain_source_into_map(vm, map_id, source)
    {
        return Ok(());
    }
/// A table scans its entries until it holds this many, so a bulk insert indexes it first.
const EAGER_INDEX: usize = 8;

/// Copies a plain `Map`, or a dense array of entry pairs, into an empty `Map` without an
/// iterator. Returns `false` for anything else, leaving the map as it was.
fn copy_plain_source_into_map(vm: &mut Vm, map_id: ObjectId, source: ObjectId) -> bool {
    if crate::vm::is_plain_map(vm, source) {
        let payload = vm.heap.header(source).payload as u32;
        if let Some(table) = vm.heap.maps.get_raw(payload) {
            }
        }
        insert_pairs(vm, map_id, &pairs);
        return true;
    }
    let Some(pairs) = dense_entry_pairs(vm, source) else {
        return false;
    };
    insert_pairs(vm, map_id, &pairs);
    true
}

/// The entry pairs of a plain array whose elements are all two-element dense arrays.
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array
        || header.shape != ShapeId::DENSE_ARRAY
        || !array_fast_path_ok(vm, id)
    {
        return None;
    }
    let elements = header.elements?;
    let Some(ElementsKind::PackedValues(items)) = vm.heap.elements.get(elements) else {
        return None;
    };
    let mut pairs = SmallVec::with_capacity(items.len());
    for &item in items {
        pairs.push(dense_entry_pair(vm, item.as_object()?)?);
    }
    Some(pairs)
}

/// Inserts entry pairs into an empty map table, reserving room once.
fn insert_pairs(vm: &mut Vm, map_id: ObjectId, pairs: &[(Value, Value)]) {
    if pairs.is_empty() {
        return;
    }
    let payload = super::keyed::ensure_slot::<(Value, Value)>(vm, map_id);
    let maps = &mut vm.heap.maps;
    let strings = &mut vm.heap.strings;
    let bigints = &vm.heap.bigints;
    let Some(mut table) = maps.get_raw_mut_removing(payload) else {
        return;
    };
    table.reserve(pairs.len());
    if !table.is_indexed() && table.len() + pairs.len() > EAGER_INDEX {
    }
    let mut wrote_gc = false;
    }
    drop(table);
    if wrote_gc {
        maps.note_write(payload);
    }
}

    let dense = vm.heap.elements.get(header.elements?)?.as_dense()?;
    match dense {
        DenseView::I32(items) => Some((
        DenseView::F64(items) => Some((
        DenseView::Values(items) => {
        DenseView::Empty => None,
}

/// Whether strings still iterate the built-in way, from the cached iteration epoch.
pub(crate) fn string_fast_path_ok(vm: &mut Vm) -> bool {
    crate::vm::string_is_intact(vm)
}

fn apply_value(vm: &mut Vm, host: Host<'_>, value: Value, f: &mut Sink<'_, '_>) -> R<()> {
    let base = vm.enter_roots();
    vm.root_temp(value);
    let outcome = f(vm, host, value);
    vm.exit_roots(base);
    outcome
}

pub(super) fn for_each_string(
    vm: &mut Vm,
    host: Host<'_>,
    id: crate::value::StringId,
    f: &mut Sink<'_, '_>,
) -> R<()> {
    // A rope or slice flattens once here, so each step reads a flat string instead of
    // walking its links; the callback runs JS, so no borrow is held between steps.
    vm.heap.strings.flatten(id);
    let mut index = 0u32;
    while let Some((piece, next)) = vm.heap.strings.next_code_point(id, index) {
        index = next;
        apply_value(vm, host, Value::from_string(piece), f)?;
    }
    Ok(())
}

pub(super) fn for_each_array(
    vm: &mut Vm,
    host: Host<'_>,
    id: ObjectId,
    f: &mut Sink<'_, '_>,
) -> R<()> {
    let mut index = 0u32;
    while index < crate::builtins::array_len(vm, id) {
        let mut value = crate::builtins::array_get(vm, id, index);
        if value.is_undefined() {
            // A hole may be inherited, and an element may have a getter.
            let key = Value::from_u32(index);
            value = crate::vm::get_element(vm, host, Value::from_object(id), key)?;
        }
        index += 1;
        apply_value(vm, host, value, f)?;
    }
    Ok(())
}
