// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `String` objects. Sloppy functions get one as `this` for every string they are called on, and
//! nearly all of them read the text as a whole, however long it is.

use super::number::{BOX_TAG_STRING, boxed_wrapper};
use super::object::str_idx;
use super::{R, err};
use crate::atom::Atom;
use crate::error::ErrorKind;
use crate::heap::ObjectKind;
use crate::shape::{DictObject, PropertyFlags};
use crate::value::{ObjectId, StringId, Value};
use crate::vm::Vm;
use crate::vm::property::bump_proto_if_needed;

#[cfg(test)]
mod tests;

/// Allocates a `String` object whose characters are not properties of it yet.
pub(crate) fn make_string_wrapper(vm: &mut Vm, proto: Option<ObjectId>, id: StringId) -> R<Value> {
    let value = boxed_wrapper(vm, proto, BOX_TAG_STRING, Value::from_string(id))?;
    let Some(object) = value.as_object() else {
        return Ok(value);
    };
    let length = Value::from_number(f64::from(vm.heap.strings.len(id)));
    let mut header = vm.heap.header(object);
    if let Some(mut dict) = vm.heap.dicts.get_raw_mut(header.aux) {
        dict.insert(Atom::LENGTH, PropertyFlags::NONE, length, Value::UNDEFINED);
    }
    header.kind = ObjectKind::BoxedString;
    vm.heap.set_header(object, &header);
    Ok(value)
}

fn unstored_text(vm: &Vm, id: ObjectId) -> Option<StringId> {
    if vm.heap.kind_of(id) != ObjectKind::BoxedString {
        return None;
    }
    vm.heap.get_inline(id, 0)?.as_string()
}

/// Whether `id` has a character at `index` that is not stored as a property.
pub(crate) fn has_character(vm: &Vm, id: ObjectId, index: u32) -> bool {
    unstored_text(vm, id).is_some_and(|text| index < vm.heap.strings.len(text))
}

/// Reads a character that is not stored as a property.
pub(crate) fn character(vm: &mut Vm, id: ObjectId, index: u32) -> Option<Value> {
    let text = unstored_text(vm, id)?;
    (index < vm.heap.strings.len(text)).then(|| str_idx(vm, text, index))
}

/// Turns the characters into properties, for everything but reading one. From then on this is
/// an object like any other, and no code has to know how a string answers.
pub(crate) fn store_characters(vm: &mut Vm, id: ObjectId) -> R<()> {
    store_characters_with(vm, id, DictObject::try_with_capacity)
}

#[inline(always)]
fn store_characters_with(
    vm: &mut Vm,
    id: ObjectId,
    alloc_dict: impl FnOnce(usize) -> Result<DictObject, ()>,
) -> R<()> {
    let Some(text) = unstored_text(vm, id) else {
        return Ok(());
    };
    let length = vm.heap.strings.len(text);
    vm.charge_work(u64::from(length))?;
    let mut header = vm.heap.header(id);
    let existing = vm.heap.dicts.get_raw(header.aux).map_or(0, |d| d.len());
    let capacity = (length as usize)
        .checked_add(existing)
        .ok_or_else(|| err(ErrorKind::RangeError, "Invalid array length"))?;
    let mut entries =
        alloc_dict(capacity).map_err(|_| err(ErrorKind::RangeError, "Invalid array length"))?;
    for index in 0..length {
        let name = vm.atoms.intern_u32(index);
        let unit = str_idx(vm, text, index);
        entries.insert(name, PropertyFlags::ENUMERABLE, unit, Value::UNDEFINED);
    }
    if let Some(mut dict) = vm.heap.dicts.get_raw_mut(header.aux) {
        for entry in dict.iter() {
            entries.insert(entry.atom, entry.flags, entry.value, entry.setter);
        }
        *dict = entries;
    }
    header.kind = ObjectKind::Ordinary;
    vm.heap.set_header(id, &header);
    bump_proto_if_needed(vm, id);
    Ok(())
}
