// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Object.keys`, `values`, `entries` and `assign`. A plain object is listed at once, and the
//! general path looks every key up again, because a getter or a proxy can change what follows.

use crate::builtins::number::box_primitive;
use crate::builtins::{Host, R, arg, make_array, make_array_owned, with_roots};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, Value};
use crate::vm::{Vm, array_from_values, atom_key_value, get_own_property_desc, plain_object};

use super::imp::{
    KeyKind, is_host_object, key_value, keys_of, nn, own_get, own_key_list, own_lookup, own_set,
};

/// Lists the enumerable string keys (`mode` 0), their values (1) or pairs of both (2), as
/// `Object.keys`, `Object.values` and `Object.entries` do.
pub(super) fn collect_kinds(vm: &mut Vm, host: Host<'_>, args: &[Value], mode: u8) -> R<Value> {
    let target = nn(arg(args, 0))?;
    with_roots(vm, |vm| {
        vm.root_temp(target);
        if let Some(id) = target.as_object()
            && let Some(list) = collect_plain(vm, id, mode)?
        {
            return Ok(list);
        }
        let mut out = Vec::new();
        for key in keys_of(vm, host, target, false)? {
            if !is_enumerable(vm, host, target, key)? {
                continue;
            }
            let value = if mode == 0 {
                key_value(vm, key)
            } else {
                own_get(vm, host, target, key)?
            };
            vm.root_temp(value);
            if mode != 2 {
                out.push(value);
                continue;
            }
            let name = key_value(vm, key);
            vm.root_temp(name);
            let pair = make_array(vm, &[name, value])?;
            vm.root_temp(pair);
            out.push(pair);
        }
        make_array_owned(vm, out)
    })
}

/// Whether the property is still there and enumerable. A host object describes its own
/// properties, for which it needs the key as a value.
#[inline(never)]
fn is_enumerable(vm: &mut Vm, host: Host<'_>, target: Value, key: KeyKind) -> R<bool> {
    if is_host_object(vm, target) {
        let key = key_value(vm, key);
        vm.root_temp(key);
        let desc = get_own_property_desc(vm, host, target, key)?;
        return Ok(desc.is_some_and(|desc| desc.enumerable == Some(true)));
    }
    let entry = own_lookup(vm, host, target, key)?;
    Ok(entry.is_some_and(|entry| entry.flags.contains(PropertyFlags::ENUMERABLE)))
}

/// Lists a plain object at once, unless a getter could change it in between.
/// Its keys are strings that all objects share.
#[inline(never)]
fn collect_plain(vm: &mut Vm, id: ObjectId, mode: u8) -> R<Option<Value>> {
    let Some(properties) = plain_object::enumerable_properties(vm, id) else {
        return Ok(None);
    };
    if mode != 0
        && properties
            .iter()
            .any(|property| property.flags.is_accessor())
    {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(properties.len());
    for property in properties {
        if mode == 1 {
            out.push(property.value);
            continue;
        }
        let key = atom_key_value(vm, property.name);
        if mode == 0 {
            out.push(key);
            continue;
        }
        let pair = array_from_values(vm, &[key, property.value]);
        vm.root_temp(pair);
        out.push(pair);
    }
    make_array_owned(vm, out).map(Some)
}

pub(super) fn assign(vm: &mut Vm, host: Host<'_>, args: &[Value]) -> R<Value> {
    let target = nn(arg(args, 0))?;
    let target = if target.is_object() {
        target
    } else {
        box_primitive(vm, host, target)?
    };
    with_roots(vm, |vm| {
        vm.root_temp(target);
        for &source in args.iter().skip(1) {
            if source.is_nullish() {
                continue;
            }
            vm.root_temp(source);
            if assign_plain(vm, host, target, source)? {
                continue;
            }
            for key in own_key_list(vm, host, source)? {
                assign_key(vm, host, target, source, key)?;
            }
        }
        Ok(target)
    })
}

/// Copies the properties of a plain object. After the first one that calls something, the
/// source may have changed, so all others are looked up again.
fn assign_plain(vm: &mut Vm, host: Host<'_>, target: Value, source: Value) -> R<bool> {
    let from = source.as_object();
    let properties = from.and_then(|id| plain_object::own_properties(vm, id));
    let (Some(properties), Some(id)) = (properties, target.as_object()) else {
        return Ok(false);
    };
    let mut called = false;
    for property in properties {
        if !called && !property.flags.contains(PropertyFlags::ENUMERABLE) {
            continue;
        }
        called = called
            || property.flags.is_accessor()
            || !plain_object::assign(vm, id, property.name, property.value);
        if called {
            let key = KeyKind::Atom(property.name);
            assign_key(vm, host, target, source, key)?;
        }
    }
    Ok(true)
}

fn assign_key(vm: &mut Vm, host: Host<'_>, target: Value, source: Value, key: KeyKind) -> R<()> {
    if is_enumerable(vm, host, source, key)? {
        let value = own_get(vm, host, source, key)?;
        vm.root_temp(value);
        own_set(vm, host, target, key, value)?;
    }
    Ok(())
}
