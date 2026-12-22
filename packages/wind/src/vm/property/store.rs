// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Own data properties, stored in a shape for as long as one can describe the object. Every
//! later access to an object without a shape has to search for the name.

use crate::atom::Atom;
use crate::error::JsError;
use crate::heap::{FLAG_IS_PROTO, ObjectKind};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::Vm;
use crate::vm::property_cold::{atom_index, convert_to_dict};

use super::{bump_proto_if_needed, type_error, write_own_slot};

/// Gives up the shape of an object that a script seems to use as a map. Every key of a map would
/// make another shape, which costs more than an entry in a dictionary and is never freed.
pub(super) fn leave_shape_of_map(vm: &mut Vm, id: ObjectId, atom: Atom) -> Result<(), JsError> {
    let header = vm.heap.header(id);
    let is_map = header.kind == ObjectKind::Ordinary
        && header.flags & FLAG_IS_PROTO == 0
        && header.shape.is_dynamic()
        && !vm.heap.shapes.expects_computed(header.shape, atom);
    if is_map {
        convert_to_dict(vm, id)?;
    }
    Ok(())
}

/// Objects that serve as a map get one key after the other. The collector then only has to look at
/// the end of the dictionary, and not at everything that was stored before.
fn add_to_dict(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    flags: PropertyFlags,
    value: Value,
) -> Result<(), JsError> {
    convert_to_dict(vm, id)?;
    let raw = vm.heap.header(id).aux;
    let dicts = &mut vm.heap.dicts;
    let end = dicts.get_raw(raw).map_or(0, |dict| dict.slots().len());
    let dict = dicts.get_raw_mut_at(raw, end);
    let mut dict = dict.ok_or_else(|| type_error("invalid dict"))?;
    let replaced = dict.insert(atom, flags, value, Value::UNDEFINED);
    drop(dict);
    if replaced.is_some() {
        dicts.note_write(raw);
    }
    Ok(())
}

/// Adds a property that `id` does not have yet. The caller knows that nothing forbids it, and
/// that the object keeps its properties itself.
pub(crate) fn add_property(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    flags: PropertyFlags,
    value: Value,
) -> Result<(), JsError> {
    let mut header = vm.heap.header(id);
    header.shape = vm.heap.shapes.transition(header.shape, atom, flags);
    if header.shape == ShapeId::DICT {
        add_to_dict(vm, id, atom, flags, value)?;
    } else {
        let shape = vm.heap.shapes.shape(header.shape);
        let offset = shape.map_or(0, |shape| shape.last_slot().offset);
        vm.heap.set_header(id, &header);
        write_own_slot(vm, id, offset, value)?;
    }
    bump_proto_if_needed(vm, id);
    Ok(())
}

/// Stores a data property whose definition was already accepted, new or not. Returns false for
/// everything that needs a dictionary, and then nothing has changed.
pub(crate) fn store_in_shape(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    flags: PropertyFlags,
    value: Value,
) -> bool {
    let header = vm.heap.header(id);
    // The other kinds look for some of their properties in a dictionary only, as do arrays
    // for a read-only length. The global object also has bindings to keep up to date.
    let suited = match header.kind {
        ObjectKind::Array => atom != Atom::LENGTH,
        ObjectKind::Ordinary | ObjectKind::Closure | ObjectKind::NativeFn => true,
        _ => false,
    };
    if !suited
        || flags.is_accessor()
        || matches!(header.shape, ShapeId::DICT | ShapeId::PROXY)
        || vm.global_object == Some(id)
        || atom_index(vm, atom).is_some()
    {
        return false;
    }
    let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) else {
        return add_property(vm, id, atom, flags, value).is_ok();
    };
    let change = |name: Atom, old: PropertyFlags| if name == atom { flags } else { old };
    if slot.flags != flags && !change_attributes(vm, id, change) {
        return false;
    }
    let stored = write_own_slot(vm, id, slot.offset, value).is_ok();
    bump_proto_if_needed(vm, id);
    stored
}

/// Changes attributes of properties without moving their values. Returns false when no shape
/// can describe the result, and then nothing has changed.
pub(crate) fn change_attributes(
    vm: &mut Vm,
    id: ObjectId,
    change: impl Fn(Atom, PropertyFlags) -> PropertyFlags,
) -> bool {
    let mut header = vm.heap.header(id);
    header.shape = vm.heap.shapes.with_attributes(header.shape, change);
    if header.shape == ShapeId::DICT {
        return false;
    }
    vm.heap.set_header(id, &header);
    true
}
