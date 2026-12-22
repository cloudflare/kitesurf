// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inherited-property assignment: setters, proxies, and read-only values on the chain.

use crate::atom::Atom;
use crate::builtins::proxy;
use crate::error::JsError;
use crate::heap::ObjectKind;
use crate::host::HostHooks;
use crate::shape::DictEntry;
use crate::value::{ObjectId, ShapeId, Value};

use super::Vm;
use super::property::{
    atom_key_value, canonical_numeric_index, is_callable, is_integer_indexed, type_error,
    typed_numeric_index_valid,
};
use super::property_cold::{is_proxy_object, normalize_proxy};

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
                    Err(type_error("property has no setter"))
                } else {
                    Ok(Some(Inherited::Refused))
                };
            }
        } else if !desc.writable.unwrap_or(true) {
            return if strict {
                Err(type_error("inherited property is not writable"))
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
            Err(type_error("cannot set property on host object"))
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
                return Err(type_error("proxy set trap returned false"));
            }
            return Ok(if allowed {
                Inherited::Handled
            } else {
                Inherited::Refused
            });
        }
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
        if header.shape == ShapeId::DICT {
            if let Some(dict) = vm.heap.dicts.get_raw(header.aux)
                && let Some(entry) = dict.get(atom).copied()
            {
                return invoke_proto_setter(vm, host, entry, atom, recv, value, strict);
            }
        } else if let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) {
            if !slot.flags.is_writable() {
                return if strict {
                    Err(type_error("inherited property is not writable"))
                } else {
                    Ok(Inherited::Refused)
                };
            }
            return Ok(Inherited::Absent);
        }
        current = header.proto;
    }
    Ok(Inherited::Absent)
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
            Err(type_error("property has no setter"))
        } else {
            Ok(Inherited::Refused)
        };
    }
    if !entry.flags.is_writable() {
        if strict {
            return Err(type_error("inherited property is not writable"));
        }
        return Ok(Inherited::Refused);
    }
    Ok(Inherited::Absent)
}
