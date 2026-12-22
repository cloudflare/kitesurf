// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Private members as an object holds them: in its shape or dictionary like properties, under
//! keys that no other code can name. Nothing inherits them, and integrity levels ignore them.

use super::Vm;
use super::call_cold::{fail, hidden_private};
use super::private_ops::avoids_shapes;
use super::property::{self, Entry, MISSING, find_private, own_private};
use super::property_cold;
use crate::atom::Atom;
use crate::error::{ErrorKind, JsError};
use crate::heap::ObjectKind;
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};

type Host<'a> = &'a mut dyn HostHooks<Vm>;
type R<T> = Result<T, JsError>;
type PF = PropertyFlags;

/// Set in the key of a private setter. A shape has no room for a second function next to the
/// getter, so an accessor is two members, and the one of the getter is always there.
const PRIVATE_SETTER_BIT: u32 = 0x1000_0000;
pub(super) const NO_READ: &str =
    "Cannot read private member from an object whose class did not declare it";
pub(super) const NO_WRITE: &str =
    "Cannot write private member to an object whose class did not declare it";

fn setter_atom(atom: Atom) -> Atom {
    Atom(atom.0 | PRIVATE_SETTER_BIT)
}

pub(super) fn private_setter(vm: &Vm, owner: ObjectId, atom: Atom) -> Value {
    own_private(vm, owner, setter_atom(atom)).map_or(Value::UNDEFINED, |(_, setter, _)| setter)
}

pub(super) fn private_owner(
    vm: &Vm,
    target: Value,
    atom: Atom,
    no_brand: &str,
) -> R<(ObjectId, Entry)> {
    let id = target.as_object().ok_or_else(|| {
        if target.is_empty() {
            JsError::new(ErrorKind::ReferenceError, "uninitialized this")
        } else {
            property::type_error(no_brand)
        }
    })?;
    if let Some(entry) = own_private(vm, id, atom) {
        return Ok((id, entry));
    }
    let owner = find_private(vm, id, atom).ok_or_else(|| property::type_error(no_brand))?;
    Ok((owner, own_private(vm, owner, atom).unwrap_or(MISSING)))
}

pub(super) fn get_private(vm: &mut Vm, host: Host<'_>, recv: Value, atom: Atom) -> R<Value> {
    if hidden_private(vm, atom) {
        return property_cold::get_hidden_private(vm, host, recv, atom);
    }
    let (_, (flags, value, _)) = private_owner(vm, recv, atom, NO_READ)?;
    if flags.is_accessor() {
        if !property::is_callable(vm, value) {
            return fail("Cannot read private member which has no getter");
        }
        return vm.call_value(value, recv, &[], host);
    }
    Ok(value)
}

pub(super) fn set_private(vm: &mut Vm, host: Host<'_>, t: Value, a: Atom, v: Value) -> R<bool> {
    let (owner, (flags, _, _)) = private_owner(vm, t, a, NO_WRITE)?;
    if flags.is_accessor() {
        let setter = private_setter(vm, owner, a);
        if !property::is_callable(vm, setter) {
            return fail("Cannot write private member which has no setter");
        }
        vm.call_value(setter, t, &[v], host)?;
        return Ok(true);
    }
    write_private(vm, owner, a, flags, v)
}

/// Writes a private field that `owner` has, and refuses to write a private method. `f` are the
/// attributes of the member, which the caller had to look up to rule out an accessor.
pub(super) fn write_private(vm: &mut Vm, owner: ObjectId, a: Atom, f: PF, v: Value) -> R<bool> {
    if !f.is_writable() {
        return fail("Cannot write to readonly private member");
    }
    replace_private(vm, owner, a, v)
}

/// No prototype cache holds a private member, so unlike other writes this one leaves them alone.
/// A counter in a static private field would otherwise empty them all the time.
fn replace_private(vm: &mut Vm, owner: ObjectId, a: Atom, v: Value) -> R<bool> {
    let header = vm.heap.header(owner);
    if header.shape == ShapeId::DICT {
        if let Some(mut dict) = vm.heap.dicts.get_raw_mut_same_bytes(header.aux)
            && let Some(slot) = dict.get_mut(a)
        {
            slot.value = v;
        }
    } else if let Some(slot) = vm.heap.shapes.lookup(header.shape, a) {
        property::write_own_slot(vm, owner, slot.offset, v)?;
    }
    Ok(true)
}

pub(super) fn has_private(vm: &Vm, value: Value, atom: Atom) -> R<bool> {
    let id = value
        .as_object()
        .ok_or_else(|| property::type_error("private in"))?;
    Ok(find_private(vm, id, atom).is_some())
}

pub(super) fn def_private(vm: &mut Vm, id: ObjectId, a: Atom, v: Value, f: PF) -> R<bool> {
    if !vm.heap.header(id).is_extensible() {
        return fail("Cannot add private member to a non-extensible object");
    }
    add_private(vm, id, a, f, v)
}

/// Host objects and proxies answer for their properties themselves, and code that finds them
/// with the shape of an ordinary object would not ask them.
fn add_private(vm: &mut Vm, id: ObjectId, a: Atom, f: PF, v: Value) -> R<bool> {
    let kind = vm.heap.kind_of(id);
    if matches!(kind, ObjectKind::Host | ObjectKind::Proxy) || avoids_shapes(a) {
        property_cold::private_dict_mut(vm, id)?.insert(a, f, v, Value::UNDEFINED);
        return Ok(true);
    }
    let shape = vm.heap.shape_of(id);
    vm.heap.shapes.prepare_with(shape, a, f);
    property::add_property(vm, id, a, f, v)?;
    Ok(true)
}

pub(super) fn def_accessor(vm: &mut Vm, id: ObjectId, a: Atom, g: Value, s: Value) -> R<bool> {
    let known = own_private(vm, id, a);
    if let Some((flags, old_get, _)) = known {
        if !flags.is_accessor() {
            return fail("Cannot redefine private member as an accessor");
        }
        let old_set = private_setter(vm, id, a);
        let twice = |new: Value, old: Value| !new.is_undefined() && !old.is_undefined();
        if twice(g, old_get) || twice(s, old_set) {
            return fail("Cannot initialize private member twice on the same object");
        }
    } else if !vm.heap.header(id).is_extensible() {
        return fail("Cannot add private member to a non-extensible object");
    }
    if known.is_none() {
        add_private(vm, id, a, PropertyFlags::ACCESSOR, g)?;
    } else if !g.is_undefined() {
        replace_private(vm, id, a, g)?;
    }
    if !s.is_undefined() {
        add_private(vm, id, setter_atom(a), PropertyFlags::ACCESSOR, s)?;
    }
    Ok(true)
}
