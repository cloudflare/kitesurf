// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::{
    FLAG_EXTENSIBLE, HostHooks, JsError, ObjectId, ObjectKind, PropertyFlags, ShapeId, Value, Vm,
    define_data_property, read_own_slot,
};
use crate::atom::Atom;
use crate::value::StringId;
use crate::vm::plain_object::own_properties;

pub(super) fn excludes(vm: &Vm, set: Option<ObjectId>, atom: Atom) -> bool {
    set.is_some_and(|id| crate::builtins::object::own_entry(vm, id, atom).is_some())
}

pub(super) fn copy_plain(vm: &mut Vm, dest: ObjectId, source: ObjectId) -> bool {
    let src = vm.heap.header(source);
    let mut dst = vm.heap.header(dest);
    if src.kind != ObjectKind::Ordinary
        || src.flags != FLAG_EXTENSIBLE
        || src.elements.is_some()
        || !src.shape.is_dynamic()
        || dst.kind != ObjectKind::Ordinary
        || dst.flags != FLAG_EXTENSIBLE
        || dst.elements.is_some()
        || dst.shape != ShapeId::EMPTY
        || dst.aux != 0
    {
        return false;
    }

    // Without getters or attribute changes the copy has exactly the source shape.
    // Validate the entire chain before committing any writes to the destination.
    let mut cursor = src.shape;
    let mut count = 0u16;
    while cursor != ShapeId::EMPTY {
        let Some(shape) = vm.heap.shapes.shape(cursor) else {
            return false;
        };
        if shape.last_slot().flags != PropertyFlags::DEFAULT || shape.last_atom().is_symbol() {
            return false;
        }
        let Some(parent) = shape.parent() else {
            return false;
        };
        cursor = parent;
        count += 1;
    }

    let inline = count.min(u16::from(dst.inline_cap));
    for offset in 0..inline {
        let value = read_own_slot(vm, source, src, offset);
        vm.heap.set_inline_value(dest, offset as u8, value);
    }
    if inline < count {
        let values = (inline..count)
            .map(|offset| read_own_slot(vm, source, src, offset))
            .collect();
        dst.aux = vm.heap.alloc_overflow(values).raw();
    }
    dst.shape = src.shape;
    vm.heap.set_header(dest, &dst);
    true
}

/// Copies a plain object to one that may have properties already. Without a getter nothing can
/// change the source in between, so one list of its properties is enough.
pub(super) fn copy_listed(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    dest: ObjectId,
    source: ObjectId,
    excluded: Option<ObjectId>,
) -> Result<bool, JsError> {
    let listed = own_properties(vm, source).filter(|properties| {
        properties
            .iter()
            .all(|property| !property.flags.is_accessor())
    });
    let Some(properties) = listed else {
        return Ok(false);
    };
    for property in properties {
        let copied = property.flags.contains(PropertyFlags::ENUMERABLE)
            && !excludes(vm, excluded, property.name);
        if copied {
            let flags = PropertyFlags::DEFAULT;
            define_data_property(vm, host, dest, property.name, property.value, flags)?;
        }
    }
    Ok(true)
}

/// Copies each character of a text as a property with its index as the name.
#[inline(never)]
pub(super) fn copy_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    dest: ObjectId,
    text: StringId,
    excluded: Option<ObjectId>,
) -> Result<(), JsError> {
    let len = vm.heap.strings.len(text);
    vm.charge_work(u64::from(len) * 8)?;
    for index in 0..len {
        let atom = vm.atoms.intern(&index.to_string());
        if excludes(vm, excluded, atom) {
            continue;
        }
        let value = Value::from_string(vm.heap.strings.slice(text, index, 1));
        define_data_property(vm, host, dest, atom, value, PropertyFlags::DEFAULT)?;
    }
    Ok(())
}

pub(super) enum Copied {
    Value(Value),
    /// The value comes from a getter or a trap.
    Read,
    Nothing,
}

/// What a spread copies for one name. The descriptor stays in here, because the getter that the
/// caller runs can spread the same object again.
#[inline(never)]
pub(super) fn describe(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    atom: Atom,
    exotic: bool,
) -> Result<Copied, JsError> {
    let found = crate::builtins::reflect::object_get_own_descriptor(vm, host, source, atom)?;
    let Some(desc) = found.filter(|desc| desc.enumerable == Some(true)) else {
        return Ok(Copied::Nothing);
    };
    if exotic || desc.is_accessor() {
        return Ok(Copied::Read);
    }
    Ok(Copied::Value(desc.value.unwrap_or(Value::UNDEFINED)))
}
