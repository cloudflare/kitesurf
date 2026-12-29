// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Property descriptors in the form of objects. Reading one looks up six names, most of which
//! neither the object nor its prototypes have.

use alloc::format;
use alloc::borrow::ToOwned;

use crate::atom::Atom;
use crate::builtins::describe::value_text;
use crate::builtins::reflect::{object_get, object_has};
use crate::builtins::{FALSE, Host, R, TRUE, err, to_bool};
use crate::error::ErrorKind;
use crate::heap::{FLAG_EXTENSIBLE, FLAG_IS_PROTO, ObjHeader, ObjectKind, SlabClass};
use crate::host::PropDesc;
use crate::shape::{PropSlot, PropertyFlags};
use crate::string::JsStringData;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::name_lists::has_no_desc_fields;
use crate::vm::ops::string_to_atom;
use crate::vm::property::{
    alloc_accessor_pair, change_attributes, pack_accessor_pair, read_own_slot, write_own_slot,
};
use crate::vm::{Vm, get_property, has_property, object_with, plain_object};

#[path = "descriptor_shortcut.rs"]
mod descriptor_shortcut;
use descriptor_shortcut::{define_shortcut_accessor, read_shortcut_desc};

use crate::builtins::proxy;
use super::define_own;
use super::imp::{Desc, KeyKind, OwnEntry, is_callable};

/// The order in which a getter or a proxy sees the lookups.
/// The specification fixes it.
pub(super) const FIELDS: [Atom; 6] = [
    Atom::ENUMERABLE,
    Atom::CONFIGURABLE,
    Atom::VALUE,
    Atom::WRITABLE,
    Atom::GET,
    Atom::SET,
];

pub(super) struct ScannedDesc {
    pub(super) value: Value,
    pub(super) get: Value,
    pub(super) set: Value,
    pub(super) flags: PropertyFlags,
    pub(super) has_data: bool,
    pub(super) has_accessor: bool,
}

#[inline(always)]
pub(super) fn scan_desc(vm: &mut Vm, desc_id: ObjectId) -> Option<ScannedDesc> {
    if vm.global_object == Some(desc_id) {
        return None;
    }
    let desc_hdr = vm.heap.header(desc_id);
    if desc_hdr.kind != ObjectKind::Ordinary
        || desc_hdr.elements.is_some()
        || matches!(desc_hdr.shape, ShapeId::DICT | ShapeId::PROXY)
        || !has_no_desc_fields(vm, desc_hdr.proto, &FIELDS)
    {
        return None;
    }
    let mut out = ScannedDesc {
        value: Value::UNDEFINED,
        get: Value::UNDEFINED,
        set: Value::UNDEFINED,
        flags: PropertyFlags::NONE,
        has_data: false,
        has_accessor: false,
    };
    let mut cursor = desc_hdr.shape;
    while cursor.is_dynamic() {
        let shape = vm.heap.shapes.shape(cursor)?;
        let atom = shape.last_atom();
        if matches!(
            atom,
            Atom::VALUE
                | Atom::WRITABLE
                | Atom::ENUMERABLE
                | Atom::CONFIGURABLE
                | Atom::GET
                | Atom::SET
        ) {
            let slot = shape.last_slot();
            if slot.flags.is_accessor() {
                return None;
            }
            let found = read_own_slot(vm, desc_id, desc_hdr, slot.offset);
            if found.is_empty() {
                return None;
            }
            match atom {
                Atom::VALUE => {
                    out.value = found;
                    out.has_data = true;
                }
                Atom::WRITABLE => {
                    out.has_data = true;
                    if to_bool(vm, found) {
                        out.flags = out.flags.union(PropertyFlags::WRITABLE);
                    }
                }
                Atom::ENUMERABLE => {
                    if to_bool(vm, found) {
                        out.flags = out.flags.union(PropertyFlags::ENUMERABLE);
                    }
                }
                Atom::CONFIGURABLE => {
                    if to_bool(vm, found) {
                        out.flags = out.flags.union(PropertyFlags::CONFIGURABLE);
                    }
                }
                Atom::GET => {
                    out.get = found;
                    out.has_accessor = true;
                }
                _ => {
                    out.set = found;
                    out.has_accessor = true;
                }
            }
        }
        cursor = shape.parent().unwrap_or(ShapeId::EMPTY);
    }
    if out.has_data && out.has_accessor {
        return None;
    }
    Some(out)
}

fn descriptor_from_object(
    vm: &mut Vm,
    host: Host<'_>,
    value: Value,
    detailed: bool,
) -> R<PropDesc> {
    let Some(id) = value.as_object() else {
        let message = if detailed {
            format!(
                "Property description must be an object: {}",
                value_text(vm, value)
            )
        } else {
            "property description must be an object".to_owned()
        };
        return Err(err(ErrorKind::TypeError, &message));
    };
    if let Some(result) = read_plain_desc(vm, id, detailed) {
        return result.map(|desc| PropDesc::from(&desc));
    }
    let mut desc = PropDesc::default();
    for field in FIELDS {
        let Some(found) = read_field(vm, host, id, field)? else {
            continue;
        };
        vm.root_temp(found);
        match field {
            Atom::ENUMERABLE => desc.enumerable = Some(to_bool(vm, found)),
            Atom::CONFIGURABLE => desc.configurable = Some(to_bool(vm, found)),
            Atom::WRITABLE => desc.writable = Some(to_bool(vm, found)),
            Atom::VALUE => desc.value = Some(found),
            _ if !found.is_undefined() && !is_callable(vm, found) => {
                if !detailed {
                    return Err(err(ErrorKind::TypeError, "accessor must be callable"));
                }
                let kind = if field == Atom::GET {
                    "Getter"
                } else {
                    "Setter"
                };
                let text = value_text(vm, found);
                return Err(err(
                    ErrorKind::TypeError,
                    &format!("{kind} must be a function: {text}"),
                ));
            }
            Atom::GET => desc.get = Some(found),
            _ => desc.set = Some(found),
        }
    }
    if desc.is_accessor() && (desc.value.is_some() || desc.writable.is_some()) {
        if !detailed {
            return Err(err(
                ErrorKind::TypeError,
                "invalid descriptor with mixed fields",
            ));
        }
        let text = value_text(vm, Value::from_object(id));
        return Err(err(
            ErrorKind::TypeError,
            &format!(
                "Invalid property descriptor. Cannot both specify accessors and a value or writable attribute, {text}"
            ),
        ));
    }
    Ok(desc)
}

fn read_plain_desc(vm: &mut Vm, id: ObjectId, detailed: bool) -> Option<R<Desc>> {
    if vm.global_object == Some(id) {
        return None;
    }
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary
        || header.elements.is_some()
        || matches!(header.shape, ShapeId::DICT | ShapeId::PROXY)
    {
        return None;
    }
    if !has_no_desc_fields(vm, header.proto, &FIELDS) {
        return None;
    }
    let mut desc = Desc::default();
    let mut cursor = header.shape;
    while cursor.is_dynamic() {
        let shape = vm.heap.shapes.shape(cursor)?;
        let slot = shape.last_slot();
        if !apply_plain_field(vm, id, header, shape.last_atom(), slot, &mut desc) {
            return None;
        }
        cursor = shape.parent().unwrap_or(ShapeId::EMPTY);
    }
    Some(validate_desc(vm, id, desc, detailed))
}

fn apply_plain_field(
    vm: &Vm,
    id: ObjectId,
    header: ObjHeader,
    atom: Atom,
    slot: PropSlot,
    desc: &mut Desc,
) -> bool {
    if !matches!(
        atom,
        Atom::ENUMERABLE
            | Atom::CONFIGURABLE
            | Atom::VALUE
            | Atom::WRITABLE
            | Atom::GET
            | Atom::SET
    ) {
        return true;
    }
    if slot.flags.is_accessor() {
        return false;
    }
    let found = read_own_slot(vm, id, header, slot.offset);
    if found.is_empty() {
        return false;
    }
    match atom {
        Atom::ENUMERABLE => desc.enumerable = Some(to_bool(vm, found)),
        Atom::CONFIGURABLE => desc.configurable = Some(to_bool(vm, found)),
        Atom::WRITABLE => desc.writable = Some(to_bool(vm, found)),
        Atom::VALUE => desc.value = Some(found),
        Atom::GET => desc.get = Some(found),
        _ => desc.set = Some(found),
    }
    true
}

fn validate_desc(vm: &Vm, id: ObjectId, desc: Desc, detailed: bool) -> R<Desc> {
    for (value, label) in [(desc.get, "Getter"), (desc.set, "Setter")] {
        let Some(found) = value else {
            continue;
        };
        if found.is_undefined() || is_callable(vm, found) {
            continue;
        }
        if !detailed {
            return Err(err(ErrorKind::TypeError, "accessor must be callable"));
        }
        let text = value_text(vm, found);
        return Err(err(
            ErrorKind::TypeError,
            &format!("{label} must be a function: {text}"),
        ));
    }
    if desc.accessor() && (desc.value.is_some() || desc.writable.is_some()) {
        if !detailed {
            return Err(err(
                ErrorKind::TypeError,
                "invalid descriptor with mixed fields",
            ));
        }
        let text = value_text(vm, Value::from_object(id));
        return Err(err(
            ErrorKind::TypeError,
            &format!(
                "Invalid property descriptor. Cannot both specify accessors and a value or \
                 writable attribute, {text}"
            ),
        ));
    }
    Ok(desc)
}

/// Defines a new non-index property directly in a plain ordinary object's shape.
/// Everything else falls back to `define_own` so exotic and existing properties stay exact.
pub(super) fn define_fast(
    vm: &mut Vm,
    host: Host<'_>,
    id: ObjectId,
    key: KeyKind,
    desc: &Desc,
) -> R<bool> {
    if let Some(result) = define_plain_new(vm, id, key, desc) {
        return result;
    }
    define_own(vm, host, id, key, desc)
}

fn define_plain_new(vm: &mut Vm, id: ObjectId, key: KeyKind, desc: &Desc) -> Option<R<bool>> {
    let KeyKind::Atom(atom) = key else {
        return None;
    };
    if vm.global_object == Some(id) {
        return None;
    }
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary
        || matches!(header.shape, ShapeId::DICT | ShapeId::PROXY)
        || crate::vm::property_cold::atom_index(vm, atom).is_some()
        || (header.shape != ShapeId::EMPTY && vm.heap.shapes.lookup(header.shape, atom).is_some())
    {
        return None;
    }
    if header.flags & FLAG_EXTENSIBLE == 0 {
        return Some(Ok(false));
    }
    let mut flags = PropertyFlags::NONE;
    if desc.enumerable == Some(true) {
        flags = flags.union(PropertyFlags::ENUMERABLE);
    }
    if desc.configurable == Some(true) {
        flags = flags.union(PropertyFlags::CONFIGURABLE);
    }
    if desc.accessor() {
        let getter = desc.get.unwrap_or(Value::UNDEFINED);
        let setter = desc.set.unwrap_or(Value::UNDEFINED);
        let flags = flags.union(PropertyFlags::ACCESSOR);
        return store_accessor_in_shape(vm, id, atom, flags, getter, setter).then_some(Ok(true));
    }
    if desc.writable == Some(true) {
        flags = flags.union(PropertyFlags::WRITABLE);
    }
    let value = desc.value.unwrap_or(Value::UNDEFINED);
    if vm.heap.shapes.at_capacity_for_room() {
        vm.heap.ensure_shapes_room();
    }
    let next = vm.heap.shapes.transition_bounded(header.shape, atom, flags);
    if next == ShapeId::DICT {
        return None;
    }
    let offset = vm.heap.shapes.shape(next).map(|s| s.last_slot().offset)?;
    if header.kind == ObjectKind::Array && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0 {
        let _ = vm.heap.own_elements(id);
    }
    vm.heap.set_shape(id, next);
    let written = if offset < u16::from(header.inline_cap) {
        vm.heap.set_inline_value(id, offset as u8, value);
        true
    } else {
        write_own_slot(vm, id, offset, value).is_ok()
    };
    if !written {
        vm.heap.set_shape(id, header.shape);
        return None;
    }
    if header.flags & FLAG_IS_PROTO != 0 {
        vm.heap.shapes.bump_proto_for_object(id);
    }
    Some(Ok(true))
}

/// Stores or updates an accessor in a shape slot on an ordinary object or materialized closure.
/// Shapes that cannot describe the result return false for the caller to use a dictionary.
pub(crate) fn store_accessor_in_shape(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    flags: PropertyFlags,
    getter: Value,
    setter: Value,
) -> bool {
    let header = vm.heap.header(id);
    let closure_ok = header.kind == ObjectKind::Closure
        && header.flags & crate::builtins::object::CLOSURE_META_FLAG != 0
        && atom != Atom::LENGTH
        && atom != Atom::NAME
        && atom != vm.atom_prototype;
    let suited = header.kind == ObjectKind::Ordinary || closure_ok;
    let valid_halves = (getter.is_undefined() || getter.is_object())
        && (setter.is_undefined() || setter.is_object());
    if !suited
        || !valid_halves
        || matches!(header.shape, ShapeId::DICT | ShapeId::PROXY)
        || vm.global_object == Some(id)
        || crate::vm::property_cold::atom_index(vm, atom).is_some()
    {
        return false;
    }
    if let Some(existing) = vm.heap.shapes.lookup(header.shape, atom) {
        return update_existing_accessor_in_shape(
            vm, id, header, existing, atom, flags, getter, setter,
        );
    }
    if header.flags & FLAG_EXTENSIBLE == 0 {
        return false;
    }
    let stored = if setter.is_undefined() {
        flags.without_accessor_pair()
    } else {
        flags.union(PropertyFlags::ACCESSOR_PAIR)
    };
    if vm.heap.shapes.at_capacity_for_room() {
        vm.heap.ensure_shapes_room();
    }
    let next = vm
        .heap
        .shapes
        .transition_bounded(header.shape, atom, stored);
    if next == ShapeId::DICT {
        return false;
    }
    let Some(offset) = vm.heap.shapes.shape(next).map(|s| s.last_slot().offset) else {
        return false;
    };
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(id));
    vm.root_temp(getter);
    vm.root_temp(setter);
    let slot_val = if setter.is_undefined() {
        getter
    } else {
        let pair = alloc_accessor_pair(vm, getter, setter);
        let pair_val = Value::from_object(pair);
        vm.root_temp(pair_val);
        pair_val
    };
    if header.kind == ObjectKind::Array && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0 {
        let _ = vm.heap.own_elements(id);
    }
    vm.heap.set_shape(id, next);
    let ok = if offset < u16::from(header.inline_cap) {
        vm.heap.set_inline_value(id, offset as u8, slot_val);
        true
    } else {
        write_own_slot(vm, id, offset, slot_val).is_ok()
    };
    if !ok {
        vm.heap.set_shape(id, header.shape);
    }
    vm.exit_roots(base);
    if ok {
        vm.heap.shapes.bump_own_accessor_epoch();
        if header.flags & FLAG_IS_PROTO != 0 {
            vm.heap.shapes.bump_proto_for_object(id);
        }
    }
    ok
}

/// Updates an existing accessor or data slot in place, upgrading it to a pair when needed.
/// Keeping the slot avoids a dictionary conversion when a getter and setter are defined apart.
#[allow(clippy::too_many_arguments)]
fn update_existing_accessor_in_shape(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    existing: PropSlot,
    atom: Atom,
    flags: PropertyFlags,
    getter: Value,
    setter: Value,
) -> bool {
    let keep_pair = existing.flags.is_accessor_pair() || !setter.is_undefined();
    let want_flags = if keep_pair {
        flags.union(PropertyFlags::ACCESSOR_PAIR)
    } else {
        flags.without_accessor_pair()
    };
    let existing_pair = if existing.flags.is_accessor_pair() {
        let Some(pair) = read_own_slot(vm, id, header, existing.offset).as_object() else {
            return false;
        };
        Some(pair)
    } else {
        None
    };
    if let Some(pair) = existing_pair
        && Some(pair) != vm.intrinsics.error_stack_pair
    {
        if existing.flags != want_flags
            && !change_attributes(
                vm,
                id,
                |name, old| {
                    if name == atom { want_flags } else { old }
                },
            )
        {
            return false;
        }
        vm.heap
            .set_payload(pair, pack_accessor_pair(getter, setter));
    } else if !keep_pair {
        if existing.flags != want_flags
            && !change_attributes(
                vm,
                id,
                |name, old| {
                    if name == atom { want_flags } else { old }
                },
            )
        {
            return false;
        }
        if write_own_slot(vm, id, existing.offset, getter).is_err() {
            return false;
        }
    } else {
        let base = vm.enter_roots();
        vm.root_temp(Value::from_object(id));
        vm.root_temp(getter);
        vm.root_temp(setter);
        let pair = alloc_accessor_pair(vm, getter, setter);
        let pair_val = Value::from_object(pair);
        vm.root_temp(pair_val);
        if existing.flags != want_flags
            && !change_attributes(
                vm,
                id,
                |name, old| {
                    if name == atom { want_flags } else { old }
                },
            )
        {
            vm.exit_roots(base);
            return false;
        }
        let ok = write_own_slot(vm, id, existing.offset, pair_val).is_ok();
        if !ok {
            vm.heap.set_shape(id, header.shape);
        }
        vm.exit_roots(base);
        if !ok {
            return false;
        }
    }
    vm.heap.shapes.bump_own_accessor_epoch();
    if header.flags & FLAG_IS_PROTO != 0 {
        vm.heap.shapes.bump_proto_for_object(id);
    }
    true
}

#[inline(always)]
fn plain_prop_atom(vm: &mut Vm, prop: Value) -> Option<Atom> {
    if let Some(symbol) = prop.as_symbol() {
        return Some(Atom::from_symbol(symbol));
    }
    let id = prop.as_string()?;
    if !id.is_gc_managed() {
        if id.0 != 0 && ((id.0 - 1) as u8).is_ascii_digit() {
            return None;
        }
        return Some(string_to_atom(vm, id));
    }
    let bytes = match vm.heap.strings.get(id)? {
        data @ (JsStringData::AsciiShort { .. } | JsStringData::AsciiLong { .. }) => {
            data.ascii_bytes()?
        }
        JsStringData::Latin1 { bytes, .. } => &**bytes,
        _ => return None,
    };
    if bytes.first().is_some_and(u8::is_ascii_digit) {
        return None;
    }
    Some(string_to_atom(vm, id))
}

/// Defines a new non-index data property on an extensible ordinary object without full
/// builtin dispatch; non-plain targets, descriptors, existing keys, or index keys bail out.
#[inline(never)]
pub(crate) fn define_property_shortcut(
    vm: &mut Vm,
    target: Value,
    prop: Value,
    desc_val: Value,
) -> Value {
    let (Some(target_id), Some(desc_id)) = (target.as_object(), desc_val.as_object()) else {
        return Value::EMPTY;
    };
    if vm.global_object == Some(target_id) {
        return Value::EMPTY;
    }
    let target_hdr = vm.heap.header(target_id);
    if target_hdr.kind != ObjectKind::Ordinary
        || target_hdr.flags & FLAG_EXTENSIBLE == 0
        || matches!(target_hdr.shape, ShapeId::DICT | ShapeId::PROXY)
    {
        return Value::EMPTY;
    }
    let Some(desc) = read_shortcut_desc(vm, desc_id) else {
        return Value::EMPTY;
    };
    let Some(atom) = plain_prop_atom(vm, prop) else {
        return Value::EMPTY;
    };
    if desc.has_accessor && desc.has_data {
        return Value::EMPTY;
    }
    if desc.has_accessor {
        return if define_shortcut_accessor(vm, target_id, target_hdr, atom, desc) {
            target
        } else {
            Value::EMPTY
        };
    }
    let next = match vm
        .heap
        .shapes
        .find_transition(target_hdr.shape, atom, desc.flags)
    {
        Some(next) => next,
        None => {
            if target_hdr.shape != ShapeId::EMPTY
                && vm.heap.shapes.lookup(target_hdr.shape, atom).is_some()
            {
                return Value::EMPTY;
            }
            vm.heap
                .shapes
                .transition_bounded(target_hdr.shape, atom, desc.flags)
        }
    };
    if next == ShapeId::DICT {
        return Value::EMPTY;
    }
    let Some(offset) = vm.heap.shapes.shape(next).map(|s| s.last_slot().offset) else {
        return Value::EMPTY;
    };
    if target_hdr.kind == ObjectKind::Array
        && target_hdr.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0
    {
        let _ = vm.heap.own_elements(target_id);
    }
    vm.heap.set_shape(target_id, next);
    if offset < u16::from(target_hdr.inline_cap) {
        vm.heap
            .set_inline_value(target_id, offset as u8, desc.value);
    } else if write_own_slot(vm, target_id, offset, desc.value).is_err() {
        vm.heap.set_shape(target_id, target_hdr.shape);
        return Value::EMPTY;
    }
    if target_hdr.flags & FLAG_IS_PROTO != 0 {
        vm.heap.shapes.bump_proto_for_object(target_id);
    }
    target
}

/// Converts an object to a descriptor, which holds only the fields that the object has or
/// inherits. The caller has a root frame open, because a later field can run page code.
pub(super) fn to_desc(vm: &mut Vm, host: Host<'_>, value: Value) -> R<Desc> {
    Ok(Desc::from(descriptor_from_object(vm, host, value, true)?))
}

/// Reads a property descriptor without the detailed messages that defineProperty uses.
pub(crate) fn to_property_descriptor(vm: &mut Vm, host: Host<'_>, value: Value) -> R<PropDesc> {
    descriptor_from_object(vm, host, value, false)
}

fn read_field(vm: &mut Vm, host: Host<'_>, id: ObjectId, field: Atom) -> R<Option<Value>> {
    if let Some(found) = plain_object::read(vm, id, field) {
        return Ok(found);
    }
    let value = Value::from_object(id);
    if vm.heap.kind_of(id) == ObjectKind::Host {
        if !has_property(vm, host, value, field)? {
            return Ok(None);
        }
        return get_property(vm, host, value, field).map(Some);
    }
    if !object_has(vm, host, value, field)? {
        return Ok(None);
    }
    object_get(vm, host, value, field, value).map(Some)
}

fn entry_to_prop(entry: OwnEntry) -> PropDesc {
    let flags = entry.flags;
    let (enumerable, configurable) = (
        flags.contains(PropertyFlags::ENUMERABLE),
        flags.contains(PropertyFlags::CONFIGURABLE),
    );
    if flags.is_accessor() {
        PropDesc::accessor(entry.value, entry.setter, enumerable, configurable)
    } else {
        PropDesc::data(entry.value, flags.is_writable(), enumerable, configurable)
    }
}
pub(crate) fn entry_from_desc(desc: &PropDesc) -> OwnEntry {
    let mut flags = PropertyFlags::NONE;
    if desc.enumerable == Some(true) {
        flags = flags.union(PropertyFlags::ENUMERABLE);
    }
    if desc.configurable == Some(true) {
        flags = flags.union(PropertyFlags::CONFIGURABLE);
    }
    if desc.is_accessor() {
        return OwnEntry {
            flags: flags.union(PropertyFlags::ACCESSOR),
            value: desc.get.unwrap_or(Value::UNDEFINED),
            setter: desc.set.unwrap_or(Value::UNDEFINED),
        };
    }
    if desc.writable == Some(true) {
        flags = flags.union(PropertyFlags::WRITABLE);
    }
    OwnEntry {
        flags,
        value: desc.value.unwrap_or(Value::UNDEFINED),
        setter: Value::UNDEFINED,
    }
}
pub(crate) fn merge_desc(vm: &Vm, cur: OwnEntry, desc: &Desc) -> Option<OwnEntry> {
    let current = entry_to_prop(cur);
    let incoming = PropDesc::from(desc);
    if !proxy::is_compatible_descriptor(vm, true, &incoming, Some(&current)) {
        return None;
    }
    Some(entry_from_desc(&proxy::merge_descriptor(
        &current, &incoming,
    )))
}
pub(super) fn fresh_entry(desc: &Desc) -> OwnEntry {
    entry_from_desc(&PropDesc::from(desc))
}
/// Creates the object that describes `entry`. It defines its properties instead of assigning
/// them, so a setter that a page adds to `Object.prototype` does not see them.
pub(super) fn entry_object(vm: &mut Vm, entry: OwnEntry) -> Value {
    let flag = |bit| {
        if entry.flags.contains(bit) {
            TRUE
        } else {
            FALSE
        }
    };
    let (first, second) = if entry.flags.is_accessor() {
        ((Atom::GET, entry.value), (Atom::SET, entry.setter))
    } else {
        let writable = flag(PropertyFlags::WRITABLE);
        ((Atom::VALUE, entry.value), (Atom::WRITABLE, writable))
    };
    let properties = [
        first,
        second,
        (Atom::ENUMERABLE, flag(PropertyFlags::ENUMERABLE)),
        (Atom::CONFIGURABLE, flag(PropertyFlags::CONFIGURABLE)),
    ];
    let base = vm.enter_roots();
    vm.root_temp(entry.value);
    vm.root_temp(entry.setter);
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = vm.intrinsics.object_proto;
    let flags = PropertyFlags::DEFAULT;
    let id = object_with(vm, SlabClass::Class2, header, flags, properties);
    vm.exit_roots(base);
    Value::from_object(id)
}

#[cfg(test)]
mod tests {
    use alloc::string::String;

    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn define_property_shortcut_handles_plain_data_shapes_and_attributes() {
        let source = r#"
            const out = [];
            const o1 = Object.defineProperty({}, "a", { value: 1 });
            const d1 = Object.getOwnPropertyDescriptor(o1, "a");
            out.push([o1.a, d1.writable, d1.enumerable, d1.configurable].join(","));

            const o2 = Object.defineProperty({ a: 1 }, "b", {});
            const d2 = Object.getOwnPropertyDescriptor(o2, "b");
            out.push(
                [o2.a, "b" in o2, d2.value, d2.writable, d2.enumerable, d2.configurable]
                    .join(","),
            );

            const o3 = Object.defineProperty(
                {},
                "",
                { writable: 0, enumerable: "", configurable: 1, value: "hi" },
            );
            const d3 = Object.getOwnPropertyDescriptor(o3, "");
            out.push([o3[""], d3.writable, d3.enumerable, d3.configurable].join(","));

            const sym = Symbol("s");
            const o4 = Object.defineProperty(
                {},
                sym,
                { value: 9, enumerable: true, writable: true, configurable: true },
                "ignored",
            );
            const d4 = Object.getOwnPropertyDescriptor(o4, sym);
            out.push([o4[sym], d4.writable, d4.enumerable, d4.configurable].join(","));

            const o5 = {};
            Object.defineProperty.call(null, o5, "c", { value: 4 });
            out.push(o5.c);

            const self = { value: 7 };
            Object.defineProperty(self, "k", self);
            const ds = Object.getOwnPropertyDescriptor(self, "k");
            out.push(
                [self.value, self.k, ds.writable, ds.enumerable, ds.configurable].join(","),
            );

            const dUnrel = { value: 5, get bad() { throw new Error("boom"); } };
            const o6 = Object.defineProperty({}, "u", dUnrel);
            out.push(o6.u);

            const nd = Object.create(null);
            nd.value = 8;
            nd.enumerable = true;
            const o7 = Object.defineProperty({}, "n", nd);
            out.push([o7.n, Object.getOwnPropertyDescriptor(o7, "n").enumerable].join(","));

            const wide = {};
            let sum = 0;
            for (let i = 0; i < 10; i++) {
                Object.defineProperty(wide, "p" + i, { value: i + 1 });
            }
            for (let i = 0; i < 10; i++) sum += wide["p" + i];
            out.push(sum);
            out.join("|");
        "#;
        assert_eq!(
            eval(source),
            "1,false,false,false|1,true,,false,false,false|hi,false,false,true|\
             9,true,true,true|4|7,7,false,false,false|5|8,true|55",
        );
        if !cfg!(feature = "gc_zeal") {
            let mut engine = crate::Engine::new().expect("engine");
            engine
                .eval_script("var dpSym = Symbol.toStringTag;")
                .expect("init symbol");
            let before = crate::counters::total(crate::counters::Event::BuiltinCall);
            let sum = engine
                .eval_script(
                    "(function() { let n = 0; \
                     for (let i = 0; i < 32; i++) { \
                       const o = Object.defineProperty({}, 'a', { value: i }); \
                       Object.defineProperty(o, 'b', { value: 1, writable: true, \
                         enumerable: true, configurable: true }); \
                       Object.defineProperty(o, dpSym, { value: 2 }); \
                       n += o.a + o.b + o[dpSym]; \
                     } return n; })()",
                )
                .expect("shortcut loop");
            assert_eq!(sum, "592");
            assert_eq!(
                crate::counters::total(crate::counters::Event::BuiltinCall) - before,
                0,
            );
        }
    }

    #[test]
    fn define_property_shortcut_invalidates_prototype_caches_and_preserves_bailouts() {
        let source = r#"
            const out = [];
            const p = {};
            const c = Object.create(p);
            let before;
            for (let i = 0; i < 4; i++) before = c.x;
            Object.defineProperty(p, "x", { value: 42 });
            let after;
            for (let i = 0; i < 4; i++) after = c.x;
            out.push(String(before) + "," + String(after));

            Object.defineProperty({}, "warm", { value: 1 });
            Object.defineProperty(
                Object.prototype,
                "enumerable",
                { value: true, configurable: true },
            );
            const ep = Object.defineProperty({}, "y", { value: 2 });
            out.push(String(Object.getOwnPropertyDescriptor(ep, "y").enumerable));
            delete Object.prototype.enumerable;
            const ep2 = Object.defineProperty({}, "z", { value: 3 });
            out.push(String(Object.getOwnPropertyDescriptor(ep2, "z").enumerable));

            const idxObj = Object.defineProperty({}, "0", { value: 9, enumerable: true });
            Object.defineProperty(idxObj, "12", { value: 12 });
            out.push([idxObj[0], idxObj["12"], Object.keys(idxObj).join("")].join(","));

            const redef = { a: 1 };
            Object.defineProperty(redef, "a", { value: 2, writable: false });
            out.push([redef.a, Object.getOwnPropertyDescriptor(redef, "a").writable].join(","));

            const errs = [];
            for (const fn of [
                () => Object.defineProperty(Object.preventExtensions({}), "a", { value: 1 }),
                () => Object.defineProperty(Object.freeze({}), "a", { value: 1 }),
                () => Object.defineProperty({}, "a"),
                () => Object.defineProperty(1, "a", { value: 1 }),
                () => Object.defineProperty({}, "a", 1),
                () => Object.defineProperty({}, "a", { get: undefined, value: 1 }),
            ]) {
                try { fn(); errs.push("ok"); } catch (e) { errs.push(e.name); }
            }
            out.push(errs.join(","));

            const accObj = Object.defineProperty({}, "g", { get() { return 13; } });
            out.push(accObj.g);

            const log = [];
            const gDesc = { get value() { log.push("v"); return 11; } };
            const gObj = Object.defineProperty(
                {},
                { toString() { log.push("k"); return "tk"; } },
                gDesc,
            );
            out.push([gObj.tk, log.join("")].join(","));

            Object.defineProperty(globalThis, "__dp_g", { value: 77, configurable: true });
            out.push([globalThis.__dp_g, __dp_g].join(","));
            delete globalThis.__dp_g;

            let trapped = "";
            const pr = new Proxy(
                {},
                { defineProperty(t, k, d) { trapped = k + ":" + d.value; return true; } },
            );
            Object.defineProperty(pr, "q", { value: 88 });
            out.push(trapped);

            out.join("|");
        "#;
        assert_eq!(
            eval(source),
            "undefined,42|true|false|9,12,0|2,false|\
             TypeError,TypeError,TypeError,TypeError,TypeError,TypeError|13|11,kv|77,77|q:88",
        );
    }

    #[test]
    fn define_accessor_keeps_plain_objects_in_shapes() {
        let source = r#"
            const out = [];
            const get = () => 7;
            const o = Object.defineProperty({}, "x", { get, enumerable: true, configurable: true });
            const d = Object.getOwnPropertyDescriptor(o, "x");
            out.push([o.x, d.enumerable, d.configurable, String(d.set)].join(","));

            const rp = {};
            Reflect.defineProperty(rp, "g", { get, set(v) {} });
            const rd = Object.getOwnPropertyDescriptor(rp, "g");
            out.push([rp.g, typeof rd.get, typeof rd.set].join(","));

            const c = Object.create(null, { y: { get, set(v) {}, configurable: true } });
            out.push([c.y, Object.getOwnPropertyDescriptor(c, "y").enumerable].join(","));

            const p = Object.defineProperties({}, { a: { value: 1 }, b: { get } });
            out.push([p.a, p.b, Object.keys(p).join("")].join(","));

            Object.defineProperty(o, "x", { get: () => 9, enumerable: true });
            out.push(o.x);

            let mixed = "ok";
            try { Object.defineProperty({}, "z", { get, value: 1 }); } catch (e) { mixed = e.name; }
            out.push(mixed);
            let bad = "ok";
            try { Object.defineProperty({}, "z", { get: 5 }); } catch (e) { bad = e.name; }
            out.push(bad);

            const gs = Object.defineProperty({}, "v", { get: () => 1, configurable: true });
            Object.defineProperty(gs, "v", {
                get: () => 3, set(x) { gs.n = x; }, configurable: true,
            });
            gs.v = 5;
            out.push([gs.v, gs.n].join(","));

            const f = Object.freeze(Object.defineProperty({}, "k", { get }));
            out.push([f.k, Object.isFrozen(f)].join(","));
            out.push(String(Object.getOwnPropertyDescriptor([1, 2], "length").value));
            out.join("|");
        "#;
        assert_eq!(
            eval(source),
            "7,true,true,undefined|7,function,function|7,false|1,7,|9|TypeError|TypeError|3,5|7,true|2",
        );
    }
}
