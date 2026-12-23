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
use crate::host::PropDesc;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, Value};
use crate::vm::{Vm, get_property, has_property, object_with, plain_object};

use crate::builtins::proxy;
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

fn descriptor_from_object(vm: &mut Vm, host: Host<'_>, value: Value, v8: bool) -> R<PropDesc> {
    let Some(id) = value.as_object() else {
        let message = if v8 {
            format!(
                "Property description must be an object: {}",
                value_text(vm, value)
            )
        } else {
            "property description must be an object".to_owned()
        };
        return Err(err(ErrorKind::TypeError, &message));
    };
    let mut desc = PropDesc::default();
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
                if !v8 {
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
        if !v8 {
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

/// Converts an object to a descriptor, which holds only the fields that the object has or
/// inherits.
pub(super) fn to_desc(vm: &mut Vm, host: Host<'_>, value: Value) -> R<Desc> {
    Ok(Desc::from(descriptor_from_object(vm, host, value, true)?))
}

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
