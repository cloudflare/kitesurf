// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inherited-property assignment: setters, proxies, and read-only values on the chain.

use crate::atom::Atom;
use crate::builtins::proxy;
use crate::error::JsError;
use crate::heap::{ObjHeader, ObjectKind};
use crate::host::HostHooks;
use crate::shape::DictEntry;
use crate::value::{ObjectId, ShapeId, Value};

use super::Vm;
use super::property_errors;
use super::property::{
    atom_key_value, canonical_numeric_index, is_callable, is_integer_indexed,
    typed_numeric_index_valid,
};
use super::property_cold::{atom_index, element_flags, is_proxy_object, normalize_proxy};

pub(super) enum Inherited {
    Handled,
    Refused,
    Absent,
}

fn set_on_host_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    (id, proto): (ObjectId, ObjectId),
    recv: Value,
    atom: Atom,
    value: Value,
    strict: bool,
) -> Result<Option<Inherited>, JsError> {
    let (handle, key) = (
        vm.heap.header(proto).host_handle(),
        atom_key_value(vm, atom),
    );
    // The page global stands in for the window behind it, so a write belongs on the window. Window
    // also accepts writes to getters such as innerWidth, so its [[Set]] decides about those.
    let is_window_of_global =
        vm.global_object == Some(id) && vm.heap.header(id).proto == Some(proto);
    if let Some(desc) = host.host_get_own_prop_desc(vm, handle, key)? {
        if desc.get.is_some() || desc.set.is_some() {
            if let Some(setter) = desc.set.filter(|&s| is_callable(vm, s)) {
                vm.call_value(setter, recv, &[value], host)?;
                return Ok(Some(Inherited::Handled));
            }
            if !is_window_of_global {
                return if strict {
                    Err(property_errors::read_only(vm, recv, atom))
                } else {
                    Ok(Some(Inherited::Refused))
                };
            }
        } else if !desc.writable.unwrap_or(true) {
            return if strict {
                Err(property_errors::read_only(vm, recv, atom))
            } else {
                Ok(Some(Inherited::Refused))
            };
        } else if !is_window_of_global {
            return Ok(Some(Inherited::Absent));
        }
    }
    if is_window_of_global {
        let ok = host.host_set_prop(vm, handle, Value::from_object(proto), atom, value)?;
        return if ok {
            Ok(Some(Inherited::Handled))
        } else if strict {
            Err(property_errors::read_only(vm, recv, atom))
        } else {
            Ok(Some(Inherited::Refused))
        };
    }
    Ok(None)
}

pub(super) fn set_on_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    recv: Value,
    atom: Atom,
    value: Value,
    strict: bool,
) -> Result<Inherited, JsError> {
    let mut current = vm.heap.header(id).proto;
    while let Some(proto) = current {
        let header = vm.heap.header(proto);
        if header.kind == ObjectKind::Host {
            if let Some(handled) =
                set_on_host_proto(vm, host, (id, proto), recv, atom, value, strict)?
            {
                return Ok(handled);
            }
            current = host.host_get_proto(vm, header.host_handle())?;
            continue;
        }
        if is_proxy_object(header) {
            normalize_proxy(vm, proto, header);
            let allowed = proxy::proxy_set(vm, host, proto, atom, value, recv)?;
            if !allowed && strict {
                return Err(property_errors::refused_by_proxy(vm, "set", atom));
            }
            return Ok(if allowed {
                Inherited::Handled
            } else {
                Inherited::Refused
            });
        }
        let header = super::observe_closure_meta(vm, proto, header, atom);
        if header.kind == ObjectKind::TypedArray
            && is_integer_indexed(vm, proto)
            && let Some(index) = canonical_numeric_index(vm, atom)
        {
            return Ok(if typed_numeric_index_valid(vm, host, proto, index) {
                Inherited::Absent
            } else {
                Inherited::Handled
            });
        }
        if let Some(writable) = unnamed_property(vm, proto, header, atom) {
            return shadow(writable, strict, || {
                property_errors::read_only(vm, recv, atom)
            });
        }
        if header.shape == ShapeId::DICT {
            if let Some(dict) = vm.heap.dicts.get_raw(header.aux)
                && let Some(entry) = dict.get(atom).copied()
            {
                return invoke_proto_setter(vm, host, entry, atom, recv, value, strict);
            }
        } else if let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) {
            return shadow(slot.flags.is_writable(), strict, || {
                property_errors::read_only(vm, recv, atom)
            });
        }
        current = header.proto;
    }
    Ok(Inherited::Absent)
}

/// What an inherited data property means for the assignment: the receiver gets a property of its
/// own, unless the inherited one is read-only.
fn shadow(
    writable: bool,
    strict: bool,
    read_only: impl FnOnce() -> JsError,
) -> Result<Inherited, JsError> {
    if writable {
        return Ok(Inherited::Absent);
    }
    if strict {
        return Err(read_only());
    }
    Ok(Inherited::Refused)
}

/// Whether an element, or the length of an array, is writable. Neither is in the shape or the
/// dictionary, and `None` leaves everything else to those.
fn unnamed_property(vm: &mut Vm, id: ObjectId, header: ObjHeader, atom: Atom) -> Option<bool> {
    if header.kind == ObjectKind::Array && atom == Atom::LENGTH {
        return Some(super::reflect_api::is_array_length_writable(vm, header));
    }
    let elements = header.elements;
    if elements.is_none() && header.kind != ObjectKind::Arguments {
        return None;
    }
    let index = atom_index(vm, atom)?;
    if let Some((flags, _)) = super::arguments::mapped_props(vm, id, index) {
        return Some(flags.is_writable());
    }
    let element = vm.heap.elements.get_elem(elements?, index)?;
    (!element.is_empty()).then(|| element_flags(header).is_writable())
}

fn invoke_proto_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    entry: DictEntry,
    atom: Atom,
    recv: Value,
    value: Value,
    strict: bool,
) -> Result<Inherited, JsError> {
    if entry.flags.is_accessor() {
        if crate::builtins::function_legacy::restricted_set_ignored(vm, recv, atom, entry.setter) {
            return Ok(Inherited::Handled);
        }
        if is_callable(vm, entry.setter) {
            vm.call_value(entry.setter, recv, &[value], host)?;
            return Ok(Inherited::Handled);
        }
        return if strict {
            Err(property_errors::read_only(vm, recv, atom))
        } else {
            Ok(Inherited::Refused)
        };
    }
    if !entry.flags.is_writable() {
        if strict {
            return Err(property_errors::read_only(vm, recv, atom));
        }
        return Ok(Inherited::Refused);
    }
    Ok(Inherited::Absent)
}

/// The prototype a string, number or other primitive reads its properties from.
pub(super) fn primitive_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Option<ObjectId>, JsError> {
    if value.is_string() {
        return Ok(vm.intrinsics.string_proto);
    }
    if value.is_number() {
        return Ok(vm.intrinsics.number_proto);
    }
    if value.is_bool() {
        return Ok(vm.intrinsics.boolean_proto);
    }
    if value.is_bigint() {
        return Ok(vm.intrinsics.bigint_proto);
    }
    let symbol = vm.atoms.intern("Symbol");
    let Some(binding) = vm.global_binding(symbol).filter(|_| value.is_symbol()) else {
        return Ok(None);
    };
    let proto = super::property::get_property(vm, host, binding.value, vm.atom_prototype)?;
    Ok(proto.as_object())
}

/// Assigns to a property of a string, number or other primitive. Only a setter or a Proxy on the
/// prototype chain can take the value, because the primitive itself has nowhere to store it.
pub(super) fn set_on_primitive(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    atom: Atom,
    value: Value,
    strict: bool,
) -> Result<bool, JsError> {
    let own = target.as_string().is_some_and(|text| {
        let length = vm.heap.strings.len(text);
        atom == Atom::LENGTH
            || super::property_cold::atom_index(vm, atom).is_some_and(|index| index < length)
    });
    let mut stored = false;
    if !own && let Some(proto) = primitive_proto(vm, host, target)? {
        let proto = Value::from_object(proto);
        stored = crate::builtins::reflect::object_set(vm, host, proto, atom, value, target)?;
    }
    if !stored && strict {
        return Err(if own {
            property_errors::read_only(vm, target, atom)
        } else {
            property_errors::on_primitive(vm, target, atom)
        });
    }
    Ok(stored)
}

#[cfg(test)]
#[path = "inherited_index_tests.rs"]
mod index_tests;

#[cfg(test)]
mod tests {
    use crate::eval_fresh;

    #[test]
    fn assigning_to_a_primitive_reaches_only_setters_and_proxies() {
        let setter = "const log = [];
            Object.defineProperty(Number.prototype, 'late', {
                set(v) { 'use strict'; log.push(typeof this, v) }, configurable: true });";
        let cases = [
            ("(5).late = 3; log", "number,3"),
            ("'abc'.length = 1; 'abc'.other = 1; 'done'", "done"),
            ("(() => { 'use strict'; 'abc'.other = 1 })()", "TypeError"),
            ("(() => { 'use strict'; 'abc'[0] = 'x' })()", "TypeError"),
            ("(() => { 'use strict'; (5)[0] = 1 })()", "TypeError"),
            ("null.x = 1", "TypeError"),
            (
                "Object.setPrototypeOf(Boolean.prototype, new Proxy({}, {
                     set(target, key, value) { log.push(key, value); return true } }));
                 true.seen = 4; log",
                "seen,4",
            ),
        ];
        for (body, expected) in cases {
            let source = format!(
                "{setter} let r; try {{ r = eval({body:?}) }} catch (e) {{ r = e.name }} String(r)"
            );
            assert_eq!(eval_fresh(&source).unwrap(), expected, "{body}");
        }
    }
}
