// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Property descriptors in the form of objects. Reading one looks up six names, most of which
//! neither the object nor its prototypes have.

use crate::atom::Atom;
use crate::builtins::describe::value_text;
use crate::builtins::reflect::{object_get, object_has};
use crate::builtins::{FALSE, Host, R, TRUE, err, to_bool};
use crate::error::ErrorKind;
use crate::heap::{ObjHeader, ObjectKind, SlabClass};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, Value};
use crate::vm::{Vm, get_property, has_property, object_with, plain_object};

use super::imp::{Desc, OwnEntry, is_callable};

/// The order in which a getter or a proxy sees the lookups.
/// The specification fixes it.
const FIELDS: [Atom; 6] = [
    Atom::ENUMERABLE,
    Atom::CONFIGURABLE,
    Atom::VALUE,
    Atom::WRITABLE,
    Atom::GET,
    Atom::SET,
];

/// Converts an object to a descriptor, which holds only the fields that the object has or
/// inherits.
pub(super) fn to_desc(vm: &mut Vm, host: Host<'_>, value: Value) -> R<Desc> {
    let type_error = |message: &str| Err(err(ErrorKind::TypeError, message));
    let Some(id) = value.as_object() else {
        return type_error(&format!(
            "Property description must be an object: {}",
            crate::builtins::describe::value_text(vm, value)
        ));
    };
    let mut desc = Desc::default();
    for field in FIELDS {
        let Some(found) = read_field(vm, host, id, field)? else {
            continue;
        };
        match field {
            Atom::ENUMERABLE => desc.enumerable = Some(to_bool(vm, found)),
            Atom::CONFIGURABLE => desc.configurable = Some(to_bool(vm, found)),
            Atom::WRITABLE => desc.writable = Some(to_bool(vm, found)),
            Atom::VALUE => desc.value = Some(found),
            _ if !found.is_undefined() && !is_callable(vm, found) => {
                let kind = if field == Atom::GET {
                    "Getter"
                } else {
                    "Setter"
                };
                let text = value_text(vm, found);
                return type_error(&format!("{kind} must be a function: {text}"));
            }
            Atom::GET => desc.get = Some(found),
            _ => desc.set = Some(found),
        }
    }
    if desc.accessor() && (desc.value.is_some() || desc.writable.is_some()) {
        let text = value_text(vm, Value::from_object(id));
        return type_error(&format!(
            "Invalid property descriptor. Cannot both specify accessors and a value or writable \
             attribute, {text}"
        ));
    }
    Ok(desc)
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
