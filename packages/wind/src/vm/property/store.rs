// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Own data properties, stored in a shape for as long as one can describe the object. Every
//! later access to an object without a shape has to search for the name.

use crate::atom::Atom;
use crate::error::JsError;
use crate::heap::{ArenaMut, FLAG_IS_PROTO, ObjHeader, ObjectKind};
use crate::shape::{DictObject, PropertyFlags};
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::Vm;
use crate::vm::property_cold::{atom_index, convert_to_dict};

use super::{bump_proto_if_needed, read_own_slot, type_error, write_own_slot};

/// Gives up the shape of an object that a script seems to use as a map. Every key of a map would
/// make another shape, which costs more than an entry in a dictionary and is never freed.
pub(super) fn leave_shape_of_map(vm: &mut Vm, id: ObjectId, atom: Atom) -> Result<(), JsError> {
    let header = vm.heap.header(id);
    let is_map = header.kind == ObjectKind::Ordinary
        && header.flags & FLAG_IS_PROTO == 0
        && header.shape.is_dynamic()
        && !vm.heap.shapes.admit_computed(header.shape, atom);
    if is_map {
        convert_to_dict(vm, id)?;
    }
    Ok(())
}

/// Objects that serve as a map get one key after the other. The collector then only has to look at
/// the end of the dictionary, and not at everything that was stored before.
fn dict_to_extend(vm: &mut Vm, id: ObjectId) -> Result<ArenaMut<'_, DictObject>, JsError> {
    convert_to_dict(vm, id)?;
    let raw = vm.heap.header(id).aux;
    let dicts = &mut vm.heap.dicts;
    let end = dicts.get_raw(raw).map_or(0, |dict| dict.slots().len());
    let dict = dicts.get_raw_mut_at(raw, end);
    dict.ok_or_else(|| type_error("invalid dict"))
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
    let header = vm.heap.header(id);
    if let Some(next) = vm.heap.shapes.find_transition(header.shape, atom, flags) {
        return enter_shape_known(vm, id, header, next, value);
    }
    add_property_slow(vm, id, header.shape, atom, flags, value)
}

/// Creates a new transition or spills `id` to a dictionary when no transition exists yet.
/// Keeping room checks and dictionary conversion cold avoids spills on steady-state adds.
#[cold]
#[inline(never)]
fn add_property_slow(
    vm: &mut Vm,
    id: ObjectId,
    shape: ShapeId,
    atom: Atom,
    flags: PropertyFlags,
    value: Value,
) -> Result<(), JsError> {
    if vm.heap.shapes.at_capacity_for_room() {
        vm.heap.ensure_shapes_room();
    }
    let next = if vm.installing_builtins {
        vm.heap.shapes.transition(shape, atom, flags)
    } else {
        vm.heap.shapes.transition_bounded(shape, atom, flags)
    };
    if next == ShapeId::DICT {
        let replaced = dict_to_extend(vm, id)?.insert(atom, flags, value, Value::UNDEFINED);
        if let Some(old) = replaced {
            let raw = vm.heap.header(id).aux;
            vm.heap.dicts.note_write(raw);
            if old.flags.is_accessor() {
                vm.heap.shapes.bump_own_accessor_epoch();
            }
        }
        bump_proto_if_needed(vm, id);
        return Ok(());
    }
    enter_shape(vm, id, next, value)
}

/// The same for a key that the program has computed. An object that seems to be a map gives up
/// its shape here.
pub(crate) fn add_computed(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    atom: Atom,
    value: Value,
) -> Result<(), JsError> {
    let flags = PropertyFlags::DEFAULT;
    if header.shape == ShapeId::DICT {
        let raw = header.aux;
        let dicts = &mut vm.heap.dicts;
        let end = dicts.get_raw(raw).map_or(0, |dict| dict.slots().len());
        let mut dict = dicts
            .get_raw_mut_at(raw, end)
            .ok_or_else(|| type_error("invalid dict"))?;
        dict.append(atom, flags, value);
        drop(dict);
        if header.flags & FLAG_IS_PROTO != 0 {
            vm.heap.shapes.bump_proto_for_object(id);
        }
        return Ok(());
    }
    if vm.heap.shapes.at_capacity_for_room() {
        vm.heap.ensure_shapes_room();
    }
    let next = if vm.installing_builtins {
        vm.heap.shapes.transition(header.shape, atom, flags)
    } else if header.flags & FLAG_IS_PROTO != 0 {
        vm.heap.shapes.transition_bounded(header.shape, atom, flags)
    } else {
        vm.heap.shapes.transition_computed(header.shape, atom)
    };
    if next == ShapeId::DICT {
        dict_to_extend(vm, id)?.append(atom, flags, value);
        if header.flags & FLAG_IS_PROTO != 0 {
            vm.heap.shapes.bump_proto_for_object(id);
        }
        return Ok(());
    }
    enter_shape_known(vm, id, header, next, value)
}

/// Stores a new property in `next`'s slot using the already-loaded header capacity and flags.
/// Avoids re-reading the header in `write_own_slot` and `bump_proto_if_needed` on inline adds.
#[inline(always)]
fn enter_shape_known(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    next: ShapeId,
    value: Value,
) -> Result<(), JsError> {
    let offset = vm
        .heap
        .shapes
        .shape(next)
        .map_or(0, |shape| shape.last_slot().offset);
    if header.kind == ObjectKind::Array && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0 {
        let _ = vm.heap.own_elements(id);
    }
    vm.heap.set_shape(id, next);
    if offset < u16::from(header.inline_cap) {
        if value.is_gc_managed() {
            vm.heap.set_inline_value(id, offset as u8, value);
        } else {
            vm.heap.set_inline_primitive(id, offset as u8, value);
        }
    } else {
        write_own_slot(vm, id, offset, value)?;
    }
    if header.flags & FLAG_IS_PROTO != 0 {
        vm.heap.shapes.bump_proto_for_object(id);
    }
    Ok(())
}

/// Stores a new property in the slot that `next` has added for it.
fn enter_shape(vm: &mut Vm, id: ObjectId, next: ShapeId, value: Value) -> Result<(), JsError> {
    let shape = vm.heap.shapes.shape(next);
    let offset = shape.map_or(0, |shape| shape.last_slot().offset);
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Array && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0 {
        let _ = vm.heap.own_elements(id);
    }
    vm.heap.set_shape(id, next);
    write_own_slot(vm, id, offset, value)?;
    bump_proto_if_needed(vm, id);
    Ok(())
}

/// Takes a property out of the slot `offset` of an object that gets the shape `next`. The later
/// ones move up, and the collector must not find anything in the slot that this leaves empty.
pub(crate) fn close_gap(
    vm: &mut Vm,
    id: ObjectId,
    offset: u16,
    next: ShapeId,
) -> Result<(), JsError> {
    let mut header = vm.heap.header(id);
    if header.kind == ObjectKind::Array && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0 {
        let _ = vm.heap.own_elements(id);
        header = vm.heap.header(id);
    }
    let shape = vm.heap.shapes.shape(header.shape);
    let last = shape.map_or(offset, |shape| shape.last_slot().offset);
    for slot in offset..last {
        let value = read_own_slot(vm, id, header, slot + 1);
        write_own_slot(vm, id, slot, value)?;
    }
    write_own_slot(vm, id, last, Value::UNDEFINED)?;
    vm.heap.set_shape(id, next);
    bump_proto_if_needed(vm, id);
    Ok(())
}

/// Packs `(getter, setter)` object ids (`0` for `undefined`) into one 64-bit payload.
/// Accessor descriptors only accept callable objects or `undefined`, so 32 bits each suffices.
#[inline(always)]
pub(crate) fn pack_accessor_pair(getter: Value, setter: Value) -> u64 {
    let g = getter.as_object().map_or(0, ObjectId::raw);
    let s = setter.as_object().map_or(0, ObjectId::raw);
    u64::from(g) | (u64::from(s) << 32)
}

/// Unpacks `(getter, setter)` from an `ObjectKind::AccessorPair` 64-bit payload.
/// Zero halves decode to `Value::UNDEFINED`.
#[inline(always)]
pub(crate) fn unpack_accessor_pair(payload: u64) -> (Value, Value) {
    let g = ObjectId::from_raw(payload as u32).map_or(Value::UNDEFINED, Value::from_object);
    let s = ObjectId::from_raw((payload >> 32) as u32).map_or(Value::UNDEFINED, Value::from_object);
    (g, s)
}

/// Allocates a 32-byte `Class0` `AccessorPair` cell holding packed `(getter, setter)` ids.
/// Keeps 10-pair objects smaller than a dictionary while letting GC trace both halves.
pub(crate) fn alloc_accessor_pair(vm: &mut Vm, getter: Value, setter: Value) -> ObjectId {
    let mut header = ObjHeader::new(ObjectKind::AccessorPair);
    header.flags = 0;
    header.payload = pack_accessor_pair(getter, setter);
    vm.rooted_alloc_object(crate::heap::SlabClass::Class0, header)
}

/// Unpacks `(getter, setter)` from a shaped accessor slot.
/// Getter-only accessors hold the getter directly; pair accessors hold a 32-byte pair cell.
#[inline(always)]
pub(crate) fn read_shaped_accessor(vm: &Vm, flags: PropertyFlags, raw: Value) -> (Value, Value) {
    if flags.is_accessor_pair()
        && let Some(pair) = raw.as_object()
    {
        let payload = vm
            .heap
            .cells
            .get(pair.raw() as usize + 1)
            .map_or(0, |cell| cell[0]);
        return unpack_accessor_pair(payload);
    }
    (raw, Value::UNDEFINED)
}

#[cold]
#[inline(never)]
fn store_accessor_in_shape(
    vm: &mut Vm,
    id: ObjectId,
    shape: ShapeId,
    atom: Atom,
    flags: PropertyFlags,
    getter: Value,
    setter: Value,
) -> bool {
    if !vm.installing_builtins || vm.heap.shapes.lookup(shape, atom).is_some() {
        return false;
    }
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(id));
    vm.root_temp(getter);
    vm.root_temp(setter);
    let (stored_flags, slot_val) = if setter.is_undefined() {
        (flags.without_accessor_pair(), getter)
    } else {
        let pair = alloc_accessor_pair(vm, getter, setter);
        let pair_val = Value::from_object(pair);
        vm.root_temp(pair_val);
        (flags.union(PropertyFlags::ACCESSOR_PAIR), pair_val)
    };
    let cur_shape = vm.heap.shape_of(id);
    if vm.heap.shapes.at_capacity_for_room() {
        vm.heap.ensure_shapes_room();
    }
    let next = vm.heap.shapes.transition(cur_shape, atom, stored_flags);
    let stored = next != ShapeId::DICT && enter_shape(vm, id, next, slot_val).is_ok();
    vm.exit_roots(base);
    if stored {
        vm.heap.shapes.bump_own_accessor_epoch();
    }
    stored
}

/// Stores a data property whose definition was already accepted, new or not. Returns false for
/// everything that needs a dictionary, and then nothing has changed.
pub(crate) fn store_in_shape(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    flags: PropertyFlags,
    value: Value,
    setter: Value,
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
        || matches!(header.shape, ShapeId::DICT | ShapeId::PROXY)
        || vm.global_object == Some(id)
        || atom_index(vm, atom).is_some()
    {
        return false;
    }
    if flags.is_accessor() {
        return store_accessor_in_shape(vm, id, header.shape, atom, flags, value, setter);
    }
    let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) else {
        return add_property(vm, id, atom, flags, value).is_ok();
    };
    let was_accessor = slot.flags.is_accessor();
    if !was_accessor
        && slot.flags == flags
        && read_own_slot(vm, id, header, slot.offset).to_bits() == value.to_bits()
    {
        return true;
    }
    let change = |name: Atom, old: PropertyFlags| if name == atom { flags } else { old };
    if slot.flags != flags && !change_attributes(vm, id, change) {
        return false;
    }
    let stored = write_own_slot(vm, id, slot.offset, value).is_ok();
    if was_accessor {
        vm.heap.shapes.bump_own_accessor_epoch();
    }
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
    let Some(shape) = vm.heap.shapes.with_attributes(header.shape, change) else {
        return false;
    };
    if shape == ShapeId::DICT {
        return false;
    }
    header.shape = shape;
    vm.heap.set_header(id, &header);
    true
}
