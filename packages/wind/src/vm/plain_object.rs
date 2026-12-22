// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The names of plain objects, read straight from their shape or dictionary. Listing them in
//! general needs a key and a descriptor for each, which costs far more than most loops do.

use crate::builtins::object::LAZY_TEXT_FLAG;
use crate::atom::Atom;
use crate::heap::ObjectKind;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};

use super::Vm;
use super::call_cold::private_raw_atom;
use super::property::read_own_slot;
use super::property_cold::atom_index;

/// An own property with a string name. The value of an accessor is its getter.
#[derive(Clone, Copy)]
pub(crate) struct NamedProperty {
    pub(crate) name: Atom,
    pub(crate) flags: PropertyFlags,
    pub(crate) value: Value,
}

/// Visits the own properties of `id` from last to first. Returns false for an object that has
/// elements, numeric names or internal slots, or whose keys something else decides.
pub(crate) fn visit_plain(vm: &Vm, id: ObjectId, mut visit: impl FnMut(NamedProperty)) -> bool {
    let header = vm.heap.header(id);
    let elements = header.elements.and_then(|raw| vm.heap.elements.get(raw));
    if header.kind != ObjectKind::Ordinary
        || header.shape == ShapeId::PROXY
        || header.flags & LAZY_TEXT_FLAG != 0
        || vm.global_object == Some(id)
        || elements.is_some_and(|elements| !elements.is_empty())
    {
        return false;
    }
    let mut take = |name: Atom, flags: PropertyFlags, value: Value| {
        if name.is_symbol() {
            return private_raw_atom(name).is_none();
        }
        if atom_index(vm, name).is_some() {
            return false;
        }
        visit(NamedProperty { name, flags, value });
        true
    };
    if header.shape == ShapeId::DICT {
        let dict = vm.heap.dicts.get_raw(header.aux);
        let mut entries = dict.into_iter().flat_map(|dict| dict.iter()).rev();
        return entries.all(|entry| take(entry.atom, entry.flags, entry.value));
    }
    let mut cursor = header.shape;
    while cursor.is_dynamic() {
        let Some(shape) = vm.heap.shapes.shape(cursor) else {
            return false;
        };
        let slot = shape.last_slot();
        let value = read_own_slot(vm, id, header, slot.offset);
        if !take(shape.last_atom(), slot.flags, value) {
            return false;
        }
        cursor = shape.parent().unwrap_or(ShapeId::EMPTY);
    }
    true
}

/// Returns the enumerable own properties of `id` in order, or `None` when it is not plain.
pub(crate) fn enumerable_properties(vm: &Vm, id: ObjectId) -> Option<Vec<NamedProperty>> {
    let mut found = Vec::new();
    let plain = visit_plain(vm, id, |property| {
        if property.flags.contains(PropertyFlags::ENUMERABLE) {
            found.push(property);
        }
    });
    found.reverse();
    plain.then_some(found)
}
