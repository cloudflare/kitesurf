// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Guarded direct iteration for plain arrays and strings whose built-in iterator is unchanged.

use super::weak::{Host, Sink, SYMBOL_ITERATOR, is_callable_value};
use crate::atom::Atom;
use crate::builtins::{R, make_array_owned};
use crate::heap::{ElementsKind, ObjectKind};
use crate::value::{ObjectId, Value};
use crate::vm::Vm;

const ARRAY_ITER_FN_GLOBAL: &str = "__ks_array_iter_fn";
const ARRAY_ITER_PROTO_GLOBAL: &str = "__ks_array_iter_proto";
const ARRAY_ITER_NEXT_GLOBAL: &str = "__ks_array_iter_next";
const STRING_ITER_FN_GLOBAL: &str = "__ks_string_iter_fn";
const STRING_ITER_PROTO_GLOBAL: &str = "__ks_string_iter_proto";
const STRING_ITER_NEXT_GLOBAL: &str = "__ks_string_iter_next";

fn intern_utf16(vm: &mut Vm, units: &[u16]) -> Value {
    let id = if units.len() == 1 && units[0] <= 0xFF {
        vm.heap.strings.intern_latin1(&[units[0] as u8])
    } else {
        vm.heap.strings.intern_utf16(units)
    };
    Value::from_string(id)
}

fn hidden_global(vm: &mut Vm, name: &str) -> Option<Value> {
    let atom = vm.atoms.intern(name);
    vm.global_binding(atom).map(|binding| binding.value)
}

fn own_data_value(vm: &Vm, id: ObjectId, atom: Atom) -> Option<Value> {
    let entry = crate::builtins::object::own_entry(vm, id, atom)?;
    if entry.flags.is_accessor() {
        return None;
    }
    Some(entry.value)
}

fn same_value(a: Value, b: Value) -> bool {
    a.to_bits() == b.to_bits()
}

fn is_native_named(vm: &Vm, value: Value, name: &str) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::NativeFn {
        return false;
    }
    vm.natives
        .get(header.aux_u32 as usize)
        .is_some_and(|native| vm.atoms.resolve(native.name) == Some(name))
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
    let array = match make_array_owned(vm, Vec::new()) {
        Ok(value) => value,
        Err(_) => {
            vm.exit_roots(base);
            return;
        }
    };
    vm.root_temp(array);
    let proto_value = match vm.call_value(iter_fn, array, &[], host) {
        Ok(iterator) => iterator
            .as_object()
            .and_then(|id| vm.heap.header(id).proto)
            .map(Value::from_object),
        Err(_) => None,
    };
    let next_atom = crate::atom::Atom::NEXT;
    let next_value = proto_value
        .and_then(Value::as_object)
        .and_then(|id| own_data_value(vm, id, next_atom));
    if let (Some(proto_value), Some(next_value)) = (proto_value, next_value) {
        vm.root_temp(proto_value);
        vm.root_temp(next_value);
        let atom = vm.atoms.intern(ARRAY_ITER_FN_GLOBAL);
        vm.declare_global(atom, iter_fn, true);
        let atom = vm.atoms.intern(ARRAY_ITER_PROTO_GLOBAL);
        vm.declare_global(atom, proto_value, true);
        let atom = vm.atoms.intern(ARRAY_ITER_NEXT_GLOBAL);
        vm.declare_global(atom, next_value, true);
    }
    vm.exit_roots(base);
}

/// Copies the elements that iterating `source` yields, when it is an array without holes and the
/// page has not changed how arrays iterate.
pub(crate) fn plain_array_values(vm: &mut Vm, source: Value) -> Option<Vec<Value>> {
    let id = source.as_object()?;
    if vm.heap.kind_of(id) != ObjectKind::Array || !array_fast_path_ok(vm, id) {
        return None;
    }
    let values: Vec<Value> = match vm.heap.elements.get(vm.heap.elements_of(id)?)? {
        ElementsKind::PackedI32(items) => items.iter().map(|&item| Value::from_i32(item)).collect(),
        ElementsKind::PackedF64(items) => items.iter().map(|&item| Value::from_f64(item)).collect(),
        ElementsKind::PackedValues(items) => items.clone(),
        ElementsKind::Empty | ElementsKind::Sparse(_) => return None,
    };
    let header = vm.heap.header(id);
    let length = crate::vm::property::current_array_length(vm, id, header, Atom::LENGTH);
    (length.as_f64() == Some(values.len() as f64) && !values.iter().any(|value| value.is_empty()))
        .then_some(values)
}

pub(crate) fn array_fast_path_ok(vm: &mut Vm, id: ObjectId) -> bool {
    let Some(array_proto) = vm.intrinsics.array_proto else {
        return false;
    };
    if vm.heap.header(id).proto != Some(array_proto) {
        return false;
    }
    let iter_atom = Atom::from_symbol(SYMBOL_ITERATOR);
    if crate::builtins::object::own_entry(vm, id, iter_atom).is_some() {
        return false;
    }
    let (Some(orig_fn), Some(orig_proto), Some(orig_next)) = (
        hidden_global(vm, ARRAY_ITER_FN_GLOBAL),
        hidden_global(vm, ARRAY_ITER_PROTO_GLOBAL),
        hidden_global(vm, ARRAY_ITER_NEXT_GLOBAL),
    ) else {
        return false;
    };
    let Some(current_fn) = own_data_value(vm, array_proto, iter_atom) else {
        return false;
    };
    if !same_value(current_fn, orig_fn) || !is_native_named(vm, current_fn, "values") {
        return false;
    }
    let Some(proto_id) = orig_proto.as_object() else {
        return false;
    };
    let next_atom = crate::atom::Atom::NEXT;
    let Some(current_next) = own_data_value(vm, proto_id, next_atom) else {
        return false;
    };
    same_value(current_next, orig_next) && is_native_named(vm, current_next, "next")
}

pub(super) fn string_fast_path_ok(vm: &mut Vm) -> bool {
    let Some(string_proto) = vm.intrinsics.string_proto else {
        return false;
    };
    let (Some(orig_fn), Some(orig_proto), Some(orig_next)) = (
        hidden_global(vm, STRING_ITER_FN_GLOBAL),
        hidden_global(vm, STRING_ITER_PROTO_GLOBAL),
        hidden_global(vm, STRING_ITER_NEXT_GLOBAL),
    ) else {
        return false;
    };
    let iter_atom = Atom::from_symbol(SYMBOL_ITERATOR);
    let Some(current_fn) = own_data_value(vm, string_proto, iter_atom) else {
        return false;
    };
    if !same_value(current_fn, orig_fn) || !is_native_named(vm, current_fn, "[Symbol.iterator]") {
        return false;
    }
    let Some(proto_id) = orig_proto.as_object() else {
        return false;
    };
    let next_atom = crate::atom::Atom::NEXT;
    let Some(current_next) = own_data_value(vm, proto_id, next_atom) else {
        return false;
    };
    same_value(current_next, orig_next) && is_native_named(vm, current_next, "next")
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
    let units = vm.heap.strings.code_units(id);
    let mut index = 0usize;
    while index < units.len() {
        let lead = units[index];
        let trail = units.get(index + 1).copied().unwrap_or(0);
        let pair = (0xD800..=0xDBFF).contains(&lead) && (0xDC00..=0xDFFF).contains(&trail);
        let step = if pair { 2 } else { 1 };
        let value = intern_utf16(vm, &units[index..index + step]);
        index += step;
        apply_value(vm, host, value, f)?;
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
